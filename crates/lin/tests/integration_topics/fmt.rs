use super::*;

#[test]
fn test_fmt_keeps_string_literals_as_written() {
    let cases = [
        "val grid = \"#..#\n.##.\n#..#\"\n",
        "val s = \"tab\there \\u{e9} \\\"q\\\"\"\n",
        "val a = \"x\n${1 + 2}\ny\"\n",
        "val b = \"a\tb ${\"in}ner\"} \\u{e9}\n  ${ 1 }\\${x}\"\n",
    ];
    for src in cases {
        let out = fmt(src);
        let expected = src.replace("${ 1 }", "${1}");
        assert_eq!(out, expected, "literal text changed");
        assert_eq!(fmt(&out), out, "not idempotent");
    }
}

#[test]
fn test_fmt_preserves_blank_line_between_leading_comments() {
    // A blank line the author leaves BETWEEN two leading comment lines is preserved (one blank;
    // runs collapse to one) — so a module-header comment block stays visually separated from the
    // doc comment of the first declaration, instead of being glued into one block. This is what
    // lets the docs generator tell the page intro apart from the first function's doc.
    let src = "// module header line 1\n// module header line 2\n\n// doc for foo\nval foo = (n: Int32): Int32 =>\n  return n + 1\n";
    let out = fmt(src);
    assert_eq!(out, src, "blank line between leading comments must be preserved");
    // Idempotent.
    assert_eq!(fmt(&out), out, "formatter not idempotent");

    // A run of 2+ blank lines between comments collapses to exactly one.
    let runs = "// a\n\n\n\n// b\nval x = (): Int32 =>\n  return 1\n";
    let collapsed = "// a\n\n// b\nval x = (): Int32 =>\n  return 1\n";
    assert_eq!(fmt(runs), collapsed, "blank-line run must collapse to one");

    // No blank between comments stays no blank (the common doc-comment-on-its-decl case).
    let glued = "// header\n// doc\nval y = (): Int32 =>\n  return 2\n";
    assert_eq!(fmt(glued), glued, "adjacent comments must stay adjacent");

    // A blank between the LAST leading comment and the declaration itself is also preserved — this
    // is the module-header-runs-straight-into-the-first-`export` case (no comment between). It lets
    // the docs generator separate the page intro from the first declaration cleanly.
    let hdr = "// module header\nval z = (): Int32 =>\n  return 3\n";
    let hdr_sep = "// module header\n\nval z = (): Int32 =>\n  return 3\n";
    assert_eq!(fmt(hdr_sep), hdr_sep, "blank between header and decl must be preserved");
    assert_eq!(fmt(&fmt(hdr_sep)), hdr_sep, "header/decl blank must be idempotent");
    // ...but a doc comment with NO blank still hugs its declaration (the overwhelmingly common case).
    assert_eq!(fmt(hdr), hdr, "doc comment with no blank must stay glued to its declaration");
}

// ── Formatter must never change program meaning ───────────────────────────────
// The formatter rebuilds source from the AST, which discards parentheses and the
// generic `<T>` list. If it doesn't re-emit them correctly the formatted code can
// silently MISCOMPILE (wrong operator precedence) or fail to compile (lost generics).
// These guard the specific defects found when first sweeping the stdlib, plus a
// general "format then run produces identical output" equivalence check.

#[test]
fn test_fmt_preserves_grouping_parens() {
    // `(a + b) / c` must keep its parens — `/` binds tighter than `+`, so dropping
    // them changes the value. Author-written parens are PRESERVED (we never strip a
    // grouping the author wrote, even when precedence makes it redundant — it reads worse
    // stripped, e.g. `(a / b) * c`), and parens are never ADDED where the author had none.
    assert_eq!(fmt("val x = (1 + 2) / 3\n").trim(), "val x = (1 + 2) / 3");
    assert_eq!(fmt("val x = (1 + 2 - 1) / 4\n").trim(), "val x = (1 + 2 - 1) / 4");
    assert_eq!(fmt("val x = a - (b - c)\n").trim(), "val x = a - (b - c)");
    // Author parens preserved even when redundant; none added when absent.
    assert_eq!(fmt("val x = (a - b) - c\n").trim(), "val x = (a - b) - c");
    assert_eq!(fmt("val x = a - b - c\n").trim(), "val x = a - b - c");
    assert_eq!(fmt("val x = (a || b) && c\n").trim(), "val x = (a || b) && c");
    // And it must actually still evaluate correctly end-to-end.
    let out = run("import { print } from \"std/io\"\nimport { toString } from \"std/string\"\nval r = (1 + 2) / 3\nprint(toString(r))\n");
    assert_eq!(out, vec!["1"], "( 1 + 2 ) / 3 should be 1, not 1 + (2/3) = 1");
}

#[test]
fn test_fmt_parenthesizes_if_as_binary_operand() {
    // A greedy-tailed primary (`if`/`match`/bare lambda) used as a binary operand MUST keep
    // parentheses: its trailing branch is parsed by consuming a full expression, so dropping the
    // parens re-associates the operator into the branch. `(if c then y else z) / 400` reparses as
    // `if c then y else (z / 400)` — a different value. Regression guard for the formatter soundness
    // bug where `fmt_binop_operand` only wrapped `BinaryOp`/`Coalesce` operands.
    assert_eq!(
        fmt("val x = (if c then a else b) / 400\n").trim(),
        "val x = (if c then a else b) / 400"
    );
    // Right operand too (left-associative `+` would otherwise swallow a following term).
    assert_eq!(
        fmt("val x = n + (if c then a else b)\n").trim(),
        "val x = n + (if c then a else b)"
    );
    // Idempotent — re-formatting the output must not strip the parens it just added.
    let once = fmt("val x = (if c then a else b) / 400\n");
    assert_eq!(fmt(&once), once, "formatter not idempotent on if-operand parens");
    // End-to-end: the value must be the grouped one. (-44 // 400 with truncating division is 0;
    // the buggy reparse `-(399/400)` would give a different result.)
    let out = run(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
         val y: Int64 = 0 - 44\nval era = (if y >= 0 then y else y - 399) / 400\nprint(toString(era))\n",
    );
    assert_eq!(out, vec!["-1"], "(if y>=0 then y else y-399)/400 with y=-44 must be -1");
}

#[test]
fn test_fmt_negative_int64_field_in_direct_object_arg() {
    // A negative integer literal in an object literal passed DIRECTLY as an argument to a function
    // with an `Int64`-field record parameter must adopt the field's Int64 type (not default to
    // Int32 and get zero-extended to 2^32-n). Regression guard for the checker fix routing object
    // literals against concrete `Type::Object` params through expected-type-directed checking.
    let out = run(
        "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n\
         type R = { \"y\": Int64 }\nval readY = (r: R): Int64 => r[\"y\"]\n\
         print(toString(readY({ \"y\": 0 - 44 })))\nprint(toString(readY({ \"y\": -44 })))\n",
    );
    assert_eq!(out, vec!["-44", "-44"], "negative Int64 field in a direct object arg must not zero-extend");
}

#[test]
fn test_fmt_implicit_else_null_omitted() {
    // A statement-position `if` with an IMPLICIT null else drops the `else null`; an
    // author-written `else null` is kept (it may signal intent).
    assert_eq!(
        fmt("val f = (d: Int32): Null =>\n  if d < INF then total = total + d\n").trim(),
        "val f = (d: Int32): Null =>\n  if d < INF then total = total + d"
    );
    assert_eq!(
        fmt("val g = (d: Int32): Null =>\n  return if d < INF then total = total + d else null\n").trim(),
        "val g = (d: Int32): Null =>\n  return if d < INF then total = total + d else null"
    );
    // The `if` as the TAIL of a multi-statement lambda body is also statement position — an
    // implicit null else there is dropped too (regression: it came back when the body is a block).
    let block_tail = fmt("val h = arr.for(item =>\n  val keep = f(item)\n  if keep then push(result, item)\n)\n");
    assert!(!block_tail.contains("else null"), "implicit else null re-added on block tail:\n{}", block_tail);
    assert_eq!(block_tail, fmt(&block_tail), "not idempotent:\n{}", block_tail);
}

#[test]
fn test_fmt_block_bodied_val_round_trips() {
    // A `val` whose RHS is a multi-statement BLOCK must render the block on its own
    // indented lines, not inlined after `= ` (which collapsed it onto one line and
    // produced unparseable source). The canonical form below must round-trip identically.
    let src = "\
val basePath =
  val env = getEnv(\"LIN_DOCS_BASE\")
  if env == null then \"\" else env
";
    let out = fmt(src);
    assert_eq!(out, src, "block-bodied val not rendered as indented block:\n{}", out);
    assert_eq!(out, fmt(&out), "block-bodied val not idempotent:\n{}", out);
    // And the formatted text must re-parse + type-check.
    let prog = format!(
        "import {{ print }} from \"std/io\"\n\
         val getEnv = (k: String): String|Null => null\n\
         {}\nprint(basePath)\n",
        out
    );
    assert!(
        lin_check_ok_source(&prog),
        "formatted block-bodied val no longer type-checks:\n{}",
        prog
    );
}

#[test]
fn test_fmt_else_if_block_branch_comment_preserved_once() {
    // A leading own-line comment on the first statement of an `else if ... then` Block
    // branch body was emitted TWICE (the If arm's `take_leading` and `fmt_block` both
    // emitted it), compounding each pass. It must appear exactly once and be idempotent.
    let src = "\
val f = (n: Int32): Int32 =>
  return if n == 0 then
    1
  else if n == 1 then
    // first branch comment
    val a = 2
    a
  else
    3
";
    let out = fmt(src);
    assert_eq!(
        out.matches("// first branch comment").count(),
        1,
        "branch-body leading comment not preserved exactly once:\n{}",
        out
    );
    assert_eq!(out, fmt(&out), "else-if branch comment fmt not idempotent:\n{}", out);
}

#[test]
fn test_fmt_array_element_trailing_comment() {
    // A trailing comment on a single-line array element stays trailing (after its comma); it is
    // NOT demoted to a leading comment on the next line. An own-line comment before an element
    // stays leading.
    let src = "val a = [\n  expect(x).toBe(1), // note\n  expect(y).toBe(2)\n]\n";
    let out = fmt(src);
    assert!(out.contains("expect(x).toBe(1), // note"), "array-element trailing comment demoted:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
    // Own-line comment before an element stays leading.
    let lead = fmt("val b = [\n  // group\n  expect(x).toBe(1),\n  expect(y).toBe(2)\n]\n");
    assert!(lead.contains("  // group\n  expect(x).toBe(1)"), "own-line array comment changed:\n{}", lead);
}

#[test]
fn test_fmt_comments_inside_type_and_object_literals_stay_with_fields() {
    // #288: comments inside a multi-line type body / object literal used to be moved after the
    // closing brace (and the type collapsed to one line). They now stay next to their field.
    let src = "export type Route = {\n  // where it starts\n  \"base\": Int32,   // offset into the global array\n  \"count\": Int32   // number of items\n}\n\nexport val mk = (id: Int32) =>\n  return {\n    \"id\": id, // the id\n    // explain why the name is derived\n    \"name\": \"n${id}\"\n  }\n";
    let out = fmt(src);
    let want = "export type Route = {\n  // where it starts\n  \"base\": Int32, // offset into the global array\n  \"count\": Int32 // number of items\n}\n\nexport val mk = (id: Int32) =>\n  return {\n    \"id\": id, // the id\n    // explain why the name is derived\n    \"name\": \"n${id}\"\n  }\n";
    assert_eq!(out, want, "comments detached or moved:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_object_field_comment_survives_inline_candidate_paths() {
    // #310 review: a comment on a field of a multi-line object literal was DELETED when the
    // enclosing expression took an inline path (method chain, `if c then {..}`).
    let chain = "val a = xs.map(x => {\n  \"a\": x, // keep me\n  \"b\": 1\n})\n";
    let out = fmt(chain);
    assert!(out.contains("// keep me"), "chain: comment dropped:\n{}", out);
    assert_eq!(out, fmt(&out), "chain: not idempotent:\n{}", out);
    let cond = "val b = if c then {\n  \"a\": 1, // keep me too\n  \"b\": 2\n} else null\n";
    let out = fmt(cond);
    assert!(out.contains("// keep me too"), "if: comment dropped:\n{}", out);
    assert_eq!(out, fmt(&out), "if: not idempotent:\n{}", out);
    let dflt = "val f = (p: Int32 = {\n  \"a\": 1, // dflt\n  \"b\": 2\n}) => p\n";
    let out = fmt(dflt);
    assert!(out.contains("// dflt"), "default: comment dropped:\n{}", out);
}

#[test]
fn test_fmt_type_body_second_trailing_comment_on_last_field_stays_below() {
    // #310 review: a second same-line comment on the LAST field used to land ABOVE that field.
    let src = "export type R = {\n  \"a\": Int, // about a\n  \"b\": Int // first\n    | String // second\n}\n";
    let out = fmt(src);
    assert_eq!(
        out,
        "export type R = {\n  \"a\": Int, // about a\n  \"b\": Int | String // first\n  // second\n}\n",
        "second comment misplaced:\n{}",
        out
    );
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_type_body_generic_comma_does_not_shift_field_comments() {
    // #310 review: the comma inside `Map<String, Int32>` is not a field separator. With a field
    // comma missing, the field count used to match by accident and the comment moved to the
    // wrong field; now such a body falls back to the generic (hoisted, never mis-placed) path.
    let ok = "export type R = {\n  \"a\": Map<String, Int32>, // about a\n  \"b\": Int // about b\n}\n";
    let out = fmt(ok);
    assert_eq!(out, ok, "generic comma shifted comments:\n{}", out);
    let missing = fmt("export type R = {\n  \"a\": Map<String, Int32>\n  \"b\": Int // about b\n}\n");
    assert!(missing.contains("// about b"), "comment lost:\n{}", missing);
    assert!(!missing.contains("Int32> // about b"), "comment shifted onto field a:\n{}", missing);
}

#[test]
fn test_fmt_preserves_author_multiline_literals() {
    // A literal the author broke across lines stays multi-line (never rolled up); an author-
    // inline literal stays inline (never rolled out).
    let ml = "val a = [\n  expect(valueOf(ok(numNode(42)))).toBe(42)\n]\n";
    assert_eq!(fmt(ml), ml, "author-multilined single-item array rolled up:\n{}", fmt(ml));
    let inline = "val b = [1, 2, 3]\n";
    assert_eq!(fmt(inline), inline, "inline array changed:\n{}", fmt(inline));
}

#[test]
fn test_fmt_multi_call_array_multiline() {
    // A multi-element array whose elements contain calls renders multi-line (packing several
    // calls on one line reads poorly). A single-call array and a plain-literal array stay inline.
    let out = fmt("val a = [expect(x).toBe(1), expect(y).toBe(2)]\n");
    assert!(out.contains("[\n  expect(x).toBe(1),\n  expect(y).toBe(2)\n]"), "multi-call array not multiline:\n{}", out);
    assert_eq!(fmt("val b = [expect(x).toBe(1)]\n").trim(), "val b = [expect(x).toBe(1)]");
    assert_eq!(fmt("val c = [1, 2, 3]\n").trim(), "val c = [1, 2, 3]");
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_bare_lambda_in_arg_position() {
    // A single-ident / wildcard, type-less lambda is bare in ARGUMENT position, parenthesised
    // elsewhere (round-trip safe — bare doesn't parse on a `val` RHS).
    assert_eq!(fmt("val x = items.map(i => i + 1)\n").trim(), "val x = items.map(i => i + 1)");
    assert_eq!(fmt("val x = items.for(_ => g())\n").trim(), "val x = items.for(_ => g())");
    assert_eq!(fmt("val f = (x) => x + 1\n").trim(), "val f = (x) => x + 1");
    // A single-call chain whose lambda arg is multi-line stays unsplit (receiver.method(...) on
    // one line); the multi-line lambda body flows beneath.
    let chain = fmt("val x = nodes.for(_ =>\n  set(adj, ai, [])\n  ai = ai + 1\n)\n");
    assert!(chain.contains("val x = nodes.for(_ =>"), "single-call chain split or lambda parenthesised:\n{}", chain);
    assert_eq!(chain, fmt(&chain), "chain not idempotent:\n{}", chain);
}

#[test]
fn test_fmt_preserves_postfix_base_parens() {
    // A binary-op (or other non-primary) used as a postfix base must stay parenthesised:
    // postfix `.`/`[]`/`()` bind tighter than binary operators.
    assert_eq!(fmt("val a = (x + y).foo()\n").trim(), "val a = (x + y).foo()");
    assert_eq!(fmt("val b = (x + y)[0]\n").trim(), "val b = (x + y)[0]");
    assert_eq!(fmt("val c = (f + g)(3)\n").trim(), "val c = (f + g)(3)");
    // Atomic / chain bases keep NO parens. (Lambda params are always parenthesised for
    // round-trip safety — ADR-002 / d6e7bdb.)
    assert_eq!(fmt("val d = arr.map(x => x).length()\n").trim(), "val d = arr.map(x => x).length()");
}

#[test]
fn test_fmt_preserves_radix_literals() {
    // The lexer discards the radix (stores only the value), so the formatter recovers the
    // original 0x/0b/0o spelling from source — flattening 0x0F to 15 would lose intent.
    assert_eq!(fmt("val m = 0x0F\n").trim(), "val m = 0x0F");
    assert_eq!(fmt("val m = 0xFF\n").trim(), "val m = 0xFF");
    assert_eq!(fmt("val b = 0b1010\n").trim(), "val b = 0b1010");
    assert_eq!(fmt("val o = 0o17\n").trim(), "val o = 0o17");
    // Decimal stays decimal; suffix, digit separators, and a negated hex literal preserved.
    assert_eq!(fmt("val d = 15\n").trim(), "val d = 15");
    assert_eq!(fmt("val s = 0xFFu8\n").trim(), "val s = 0xFFu8");
    assert_eq!(fmt("val g = 0xDEAD_BEEF\n").trim(), "val g = 0xDEAD_BEEF");
    assert_eq!(fmt("val n = -0x10\n").trim(), "val n = -0x10");
    // The motivating case: hex preserved AND the author's grouping parens preserved.
    assert_eq!(
        fmt("val packNibbles = (high: Int32, low: Int32): Int32 =>\n  return (high << 4) | (low & 0x0F)\n").trim(),
        "val packNibbles = (high: Int32, low: Int32): Int32 =>\n  return (high << 4) | (low & 0x0F)"
    );
    // Idempotent.
    assert_eq!(fmt("val m = 0x0F\n"), fmt(&fmt("val m = 0x0F\n")));
}

#[test]
fn test_fmt_preserves_generic_type_params() {
    // The `<T, U>` list is not in the surface text the parser keeps as tokens — the
    // formatter must re-emit it from `Expr::Function::type_params` or the body's T/U
    // become "Unknown type". This is exactly what broke stdlib `map`/`filter`/`reduce`.
    assert_eq!(
        fmt("val map = <T, U>(arr: T[], f: (T) => U): U[] => lin_map(arr, f)\n").trim(),
        "val map = <T, U>(arr: T[], f: (T) => U): U[] => lin_map(arr, f)"
    );
    assert_eq!(
        fmt("val id = <T>(x: T): T => x\n").trim(),
        "val id = <T>(x: T): T => x"
    );
    // A generic type APPLICATION (`Name<Args>` referencing a generic type) must round-trip with
    // angle brackets — NOT be rewritten to `Name[Args]` (array syntax), which changes meaning and
    // no longer parses. Regression for the std/event `val b: Bus<Int32> = …` corruption.
    assert_eq!(
        fmt("type Bus<T> = { \"v\": T }\nval mk = <T>(x: T): Bus<T> => { \"v\": x }\n").trim(),
        "type Bus<T> = { \"v\": T }\nval mk = <T>(x: T): Bus<T> => { \"v\": x }"
    );
}

#[test]
fn test_fmt_run_equivalence() {
    // The strongest guard: formatting must not change runtime behaviour. Compile+run a
    // program with precedence-sensitive arithmetic and a generic call both before and
    // after formatting; the output must be identical.
    let source = "import { print } from \"std/io\"\n\
import { toString } from \"std/string\"\n\
import { map, reduce, range } from \"std/iter\"\n\
val poly = (n: Int32): Int32 => (n + 1) * (n - 1) / 2\n\
val doubled = <T>(xs: T[], f: (T) => T): T[] => xs.map(f)\n\
val xs = range(1, 5).map(i => poly(i))\n\
val total = xs.reduce(0, (a, x) => a + x)\n\
print(toString(total))\n";
    let formatted = fmt(source);
    let before = run(source);
    let after = run(&formatted);
    assert_eq!(before, after, "formatting changed program output\nformatted:\n{}", formatted);
}

#[test]
fn test_fmt_parenthesized_function_return_type_round_trips() {
    // The formatter must round-trip a parenthesised function return type meaning-preservingly:
    // it may canonicalise `((AnyVal) => AnyVal)` to the redundant-paren-free `(AnyVal) => AnyVal`, but
    // the formatted output must re-parse, re-type-check, and produce the same runtime result.
    let source = "import { print } from \"std/io\"\n\
val mk = (h: AnyVal): ((AnyVal) => AnyVal) => (x: AnyVal): AnyVal => x\n\
val f = mk({})\n\
print(f(42))\n";
    let formatted = fmt(source);
    // Idempotent: formatting the formatted output is a fixed point.
    assert_eq!(formatted, fmt(&formatted), "formatter not idempotent\n{formatted}");
    // Run-equivalent: same output before and after formatting.
    let before = run(source);
    let after = run(&formatted);
    assert_eq!(before, vec!["42"]);
    assert_eq!(before, after, "formatting changed program output\nformatted:\n{formatted}");
}

#[test]
fn test_fmt_idempotent() {
    // Source with varied constructs: if/match/function/objects/arrays/imports/types.
    let source = r#"import { print } from "std/io"
import { map, filter, reduce, for } from "std/iter"
import { toString } from "std/string"

type Point = { "x": Int32, "y": Int32 }

val add = (a: Int32, b: Int32): Int32 => a + b

val describe = (n: Int32): String =>
  return match n
    has Int32 when n > 0 => "positive"
    has Int32 when n < 0 => "negative"
    else => "zero"

val items = [1, 2, 3, 4, 5]

val doubled = items.map(x => x * 2)

val obj = { "name": "Alice", "age": 30 }

if true then
  print("hello")
else
  print("world")

val result = items.filter(x => x > 2).map(x => x * 10).reduce(0, (a, b) => a + b)
"#;

    let formatted_once = fmt(source);
    let formatted_twice = fmt(&formatted_once);

    assert_eq!(
        formatted_once, formatted_twice,
        "formatter is not idempotent!\nFirst pass:\n{}\nSecond pass:\n{}",
        formatted_once, formatted_twice
    );
}

#[test]
fn test_fmt_preserves_leading_comments() {
    // Own-line comments at top level and inside a block (function body) must survive
    // as leading lines on the statement that follows them, at that statement's indent.
    let source = r#"import { print } from "std/io"

// top-level leading comment
val x = 1

val f = (n: Int32): Int32 =>
  // in-block leading comment
  val y = n + 1
  return y
"#;
    let out = fmt(source);
    assert!(out.contains("// top-level leading comment\nval x = 1"), "top-level leading comment lost or misplaced:\n{}", out);
    assert!(out.contains("  // in-block leading comment\n  val y = n + 1"), "in-block leading comment lost or misplaced:\n{}", out);
    // Idempotent.
    assert_eq!(out, fmt(&out), "leading-comment format not idempotent:\n{}", out);
}

#[test]
fn test_fmt_preserves_trailing_comments() {
    // A trailing comment after a single-line statement round-trips with exactly one space.
    let source = "val x = 1 // note\n";
    let out = fmt(source);
    assert!(out.contains("val x = 1 // note"), "trailing comment lost:\n{}", out);
    // Exactly one space before the comment (no double space, no tab).
    assert!(!out.contains("val x = 1  // note"), "trailing comment not canonicalised to one space:\n{}", out);
    // Idempotent.
    assert_eq!(out, fmt(&out), "trailing-comment format not idempotent:\n{}", out);
}

#[test]
fn test_fmt_else_if_chain_stays_flat() {
    // A flat `else if` chain must NOT nest one indent level deeper per arm (no
    // `else { if … else { if … } }` staircase). Each `else if` sits at the `if` indent.
    // The branch values are long enough that the chain cannot collapse to one inline line.
    let source = "val f = (kind: Int32): Int32 =>\n  return if kind == 1 then 1000000 + 1000000\n  else if kind == 2 then 2000000 + 2000000\n  else if kind == 3 then 3000000 + 3000000\n  else 9000000 + 9000000\n";
    let out = fmt(source);
    assert!(out.contains("\n  else if kind == 2 then"), "else-if not flat:\n{}", out);
    assert!(out.contains("\n  else if kind == 3 then"), "else-if not flat:\n{}", out);
    // No deep staircase indent (8+ spaces before an `if`).
    assert!(!out.contains("        if kind =="), "else-if chain nested into a staircase:\n{}", out);
    assert_eq!(out, fmt(&out), "else-if chain format not idempotent:\n{}", out);
}

#[test]
fn test_fmt_preserves_inline_branch_comments() {
    // Trailing comments on each arm of a one-line `if/else if` chain must stay attached
    // to their branch body when the chain is re-rendered in block form.
    let source = "val f = (k: Int32): Int32 =>\n  return if k == 1 then 10 // one\n  else if k == 2 then 20 // two\n  else 0 // other\n";
    let out = fmt(source);
    assert!(out.contains("10 // one"), "then-branch comment lost:\n{}", out);
    assert!(out.contains("20 // two"), "else-if-branch comment lost:\n{}", out);
    assert!(out.contains("0 // other"), "else-branch comment lost:\n{}", out);
    // All three comments survive (none dropped, none duplicated).
    assert_eq!(out.matches("//").count(), 3, "branch comment count changed:\n{}", out);
    assert_eq!(out, fmt(&out), "branch-comment format not idempotent:\n{}", out);
}

#[test]
fn test_fmt_comments_idempotent() {
    // A fixture mixing own-line, trailing, and indented in-block comments.
    let source = r#"import { print } from "std/io"

// leading on a val
val total = 10 // trailing on a val

val classify = (n: Int32): String =>
  // explain the branch below
  val label = if n > 0 then "pos" else "nonpos"
  return label // trailing inside a block
"#;
    let pass1 = fmt(source);
    let pass2 = fmt(&pass1);
    assert_eq!(pass1, pass2, "comment formatting not idempotent\npass1:\n{}\npass2:\n{}", pass1, pass2);
    // All four comments survive.
    for needle in ["// leading on a val", "// trailing on a val", "// explain the branch below", "// trailing inside a block"] {
        assert!(pass1.contains(needle), "comment {:?} dropped:\n{}", needle, pass1);
    }
}

#[test]
fn test_fmt_rule1_chain_threshold() {
    // Rule 1: a chain with MORE than CHAIN_INLINE_MAX (2) calls is always multiline,
    // regardless of length. 4 calls → one `.method(...)` per line.
    let source = "import { range, map, filter, reduce } from \"std/array\"\nval total = range(0, n).map(x => x * 2).filter(x => x % 3 == 0).reduce(0, (acc, x) => acc + x)\n";
    let out = fmt(source);
    let expected = "val total = range(0, n)\n  .map(x => x * 2)\n  .filter(x => x % 3 == 0)\n  .reduce(0, (acc, x) => acc + x)";
    assert!(out.contains(expected), "Rule 1 chain not multiline:\n{}", out);
    // A 2-call chain still stays inline.
    let two = fmt("import { range, map } from \"std/array\"\nval a = range(0, n).map(x => x)\n");
    assert!(two.contains("val a = range(0, n).map(x => x)"), "2-call chain should stay inline:\n{}", two);
    assert_eq!(out, fmt(&out), "Rule 1 not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rule2_preserve_blank_lines() {
    // Rule 2: a source blank between two statements is preserved; adjacent statements
    // stay tight (no auto-injected blank); runs of 2+ blanks collapse to one.
    let adjacent = "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n";
    let out = fmt(adjacent);
    assert_eq!(out, "import { print } from \"std/io\"\nimport { toString } from \"std/string\"\n", "adjacent imports must stay tight:\n{:?}", out);

    let with_blank = "val a = 1\n\nval b = 2\n";
    assert_eq!(fmt(with_blank), "val a = 1\n\nval b = 2\n", "source blank not preserved");

    let many_blanks = "val a = 1\n\n\n\nval b = 2\n";
    assert_eq!(fmt(many_blanks), "val a = 1\n\nval b = 2\n", "blank run not collapsed to one");

    let no_blank = "val a = 1\nval b = 2\n";
    assert_eq!(fmt(no_blank), "val a = 1\nval b = 2\n", "blank auto-injected between adjacent vals");

    assert_eq!(fmt(with_blank), fmt(&fmt(with_blank)), "Rule 2 not idempotent");
}

#[test]
fn test_fmt_rule3_no_trailing_commas() {
    // Rule 3 (formatter half): multiline array/object literals have NO trailing comma.
    let arr = "val xs = [1000000000, 2000000000, 3000000000, 4000000000, 5000000000, 6000000000]\n";
    let out = fmt(arr);
    assert!(out.contains('\n'), "array should be multiline:\n{}", out);
    assert!(!out.contains(",\n]"), "trailing comma before ]:\n{}", out);
    let obj = "val o = { \"aaaaaaaaaaaaaaaaaaaaaaa\": 1, \"bbbbbbbbbbbbbbbbbbbbbbb\": 2, \"ccccccccccccccccccc\": 3 }\n";
    let out2 = fmt(obj);
    assert!(out2.contains('\n'), "object should be multiline:\n{}", out2);
    assert!(!out2.contains(",\n}"), "trailing comma before }}:\n{}", out2);
    assert_eq!(out, fmt(&out), "Rule 3 array not idempotent");
    assert_eq!(out2, fmt(&out2), "Rule 3 object not idempotent");
}

#[test]
fn test_fmt_rule4_recursive_multiline() {
    // Author-intent layout: a nested literal the AUTHOR broke across lines stays multi-line; a
    // nested literal the author wrote INLINE stays inline (we never roll a multi-line literal up,
    // and never roll an author-inline one out). Here the author broke every level → fully nested.
    let source = "val node = {\n  \"node\": {\n    \"kind\": \"num\",\n    \"value\": tokens[pos][\"text\"].parseInt32()\n  },\n  \"pos\": pos + 1\n}\n";
    let out = fmt(source);
    assert_eq!(out, source, "author-multilined nested object not preserved:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);

    // Author wrote the inner object INLINE inside a multi-line outer array → inner stays inline.
    let mixed = "val fields = [\n  { \"tag\": 1, \"bytes\": [72, 105] },\n  { \"tag\": 2, \"bytes\": [255, 0, 128] }\n]\n";
    let mout = fmt(mixed);
    assert_eq!(mout, mixed, "author-inline inner literals not preserved:\n{}", mout);
    assert_eq!(mout, fmt(&mout), "mixed not idempotent:\n{}", mout);
}

#[test]
fn test_fmt_rule5a_trailing_lambda() {
    // Rule 5a: a call whose last arg is a multiline lambda with an array body keeps
    // `() => [` together on the call line; earlier short args stay inline. The array body
    // has two elements so it genuinely renders multiline.
    let source = "val t = test(\"evaluates a single number\", () => [expect(valueOf(\"forty-two-ish\")).toBe(42), expect(valueOf(\"seventy-seven\")).toBe(77)])\n";
    let out = fmt(source);
    assert!(out.contains("test(\"evaluates a single number\", () => [\n"), "Rule 5a `() => [` not kept together:\n{}", out);
    // The `=> [` collapse puts the array's `]` at the call indent, so the call's `)` glues
    // directly → the close reads `])` (no stray `)` line).
    assert!(out.contains("\n  expect(valueOf(\"forty-two-ish\")).toBe(42),\n  expect(valueOf(\"seventy-seven\")).toBe(77)\n])"), "Rule 5a body/close not laid out:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule 5a not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rule5b_fully_split_args() {
    // Rule 5b: when a NON-last arg is a multiline lambda, fully split the arg list —
    // open paren, each arg on its own line at child indent, multiline lambda renders
    // `param =>` then body indented, close paren on its own line.
    let source = "var total = 0\nval acc = worker(n =>\n  total = total + n\n  return total, () => null)\n";
    let out = fmt(source);
    let expected = "val acc = worker(\n  n =>\n    total = total + n\n    return total,\n  () => null\n)";
    assert!(out.contains(expected), "Rule 5b fully-split layout wrong:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule 5b not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rule6_comment_hoist() {
    // A comment between a lambda's `=>` and its array body (inside the call's parentheses, so the
    // body is a single expression) hoists above the statement and is kept.
    let source = "import { test, expect, toBe, tokenize } from \"std/test\"\ntest(\"tokenizes each arithmetic operator\", () =>\n  // --- Operators ---\n  [\n    expect(tokenize(\"+\")[0][\"kind\"]).toBe(\"op\"),\n    expect(tokenize(\"-\")[0][\"kind\"]).toBe(\"op\")\n  ])\n";
    let out = fmt(source);
    assert!(out.contains("// --- Operators ---\ntest(") && !out.contains("return"), "Rule 6 comment lost its statement:\n{}", out);
    assert_eq!(out.matches("//").count(), 1, "Rule 6 comment count changed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule 6 not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rulei_iii_test_array_full_target() {
    // Full target for the three test-suite-array rules combined: comment hoisted above the
    // first test (Rule ii), closing `)` on its own line (Rule i), and a blank line between the
    // two consecutive `test(...)` elements (Rule iii). The short second test stays inline.
    let source = "import { test, expect, toBe, suite } from \"std/test\"\nval s = suite(\"bits\", [\n  test(\"plain bitwise operators\", () =>\n    // --- Plain bitwise operators ---\n    [\n      expect(12 & 10).toBe(8),\n      expect(12 | 10).toBe(14),\n      expect(255 >> 4).toBe(15)\n    ]),\n  test(\"UInt8 flat array holds 0..255 unboxed\", () => [expect(1).toBe(1)])\n])\n";
    let out = fmt(source);
    let expected = "import { test, expect, toBe, suite } from \"std/test\"\nval s = suite(\"bits\", [\n  // --- Plain bitwise operators ---\n  test(\"plain bitwise operators\", () =>\n    [\n      expect(12 & 10).toBe(8),\n      expect(12 | 10).toBe(14),\n      expect(255 >> 4).toBe(15)\n    ]\n  ),\n\n  test(\"UInt8 flat array holds 0..255 unboxed\", () => [expect(1).toBe(1)])\n])\n";
    assert_eq!(out, expected, "full target mismatch:\n{}", out);
    assert_eq!(out.matches("//").count(), 1, "comment count changed:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rulei_close_paren_own_line() {
    // A call whose last arg is a lambda with an array body: `() => [` collapses (Rule 6, body
    // attached), the body breaks, and since the `]` lands at the call indent the closing `)`
    // glues → `])`.
    let source = "val t = test(\"plain bitwise operators\", () =>\n  [\n    expect(valueOf(\"forty-two-ish\")).toBe(42),\n    expect(valueOf(\"seventy-seven\")).toBe(77)\n  ])\n";
    let out = fmt(source);
    let expected = "val t = test(\"plain bitwise operators\", () => [\n  expect(valueOf(\"forty-two-ish\")).toBe(42),\n  expect(valueOf(\"seventy-seven\")).toBe(77)\n])\n";
    assert_eq!(out, expected, "Rule i close-paren layout wrong:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule i not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rulei_single_line_lambda_keeps_paren_glued() {
    // Rule i scope: a single-line lambda arg (body does NOT span multiple lines) keeps the `)`
    // glued — the close-paren-on-own-line rule applies only to multi-line lambda bodies.
    let source = "val t = test(\"name\", () => [expect(1).toBe(1)])\n";
    let out = fmt(source);
    assert_eq!(out, "val t = test(\"name\", () => [expect(1).toBe(1)])\n", "single-line lambda `)` not glued:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rulei_comment_in_array_hoist() {
    // Rule ii: a comment between a lambda's `=>` and its array body, where the lambda is the
    // last arg of a `test(...)` array element, hoists to a leading comment of that element.
    let source = "val s = suite(\"bitwise behaviour\", [\n  test(\"plain bitwise operators\", () =>\n    // note A\n    [\n      expect(120000 & 100000).toBe(34464),\n      expect(255000 >> 4).toBe(15937)\n    ])\n])\n";
    let out = fmt(source);
    assert!(out.contains("  // note A\n  test(") && !out.contains("return"), "Rule ii comment lost its statement:\n{}", out);
    assert_eq!(out.matches("//").count(), 1, "Rule ii comment count changed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule ii not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleiii_blank_between_test_elements() {
    // Rule iii: exactly one blank line between two consecutive `test(...)` array elements,
    // even when the source had none. Idempotent (a second pass adds no further blank).
    let source = "val s = suite(\"x\", [\n  test(\"alpha case\", () =>\n    [\n      expect(120000 & 100000).toBe(34464),\n      expect(255000 >> 4).toBe(15937)\n    ]),\n  test(\"beta case\", () =>\n    [\n      expect(120000 | 100000).toBe(185536),\n      expect(4 << 8).toBe(1024)\n    ])\n])\n";
    let out = fmt(source);
    assert!(out.contains("  ),\n\n  test(\"beta case\""), "Rule iii blank not injected between tests:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule iii not idempotent:\n{}", out);
    // No double blank on a re-sweep.
    assert!(!out.contains("\n\n\n"), "Rule iii produced a double blank:\n{}", out);
}

#[test]
fn test_fmt_ruleiii_non_test_array_gets_no_blank() {
    // Rule iii scope: a non-`test` call array gets NO blank line injected between elements.
    let source = "val xs = [\n  foo(\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\", () =>\n    [\n      aaaaaaaaaaaaaaa(1),\n      bbbbbbbbbbbbbbb(2)\n    ]),\n  foo(\"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb\", () =>\n    [\n      ccccccccccccccc(3),\n      ddddddddddddddd(4)\n    ])\n]\n";
    let out = fmt(source);
    assert!(!out.contains("\n\n"), "non-test array got a blank line injected:\n{}", out);
    assert_eq!(out, fmt(&out), "non-test array not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleA_author_multiline_if_stays_multiline() {
    // Rule A: an `if` the author wrote multiline (then/else on their own lines) stays
    // multiline (block form) even though it would fit on one line.
    let source = "val sumTo = (n: Int32, acc: Int32): Int32 =>\n  return if n == 0 then acc\n  else sumTo(n - 1, acc + n)\n";
    let out = fmt(source);
    let expected = "val sumTo = (n: Int32, acc: Int32): Int32 =>\n  return if n == 0 then\n    acc\n  else\n    sumTo(n - 1, acc + n)\n";
    assert_eq!(out, expected, "Rule A author-multiline if collapsed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule A not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleA_author_inline_if_stays_inline() {
    // Rule A: an `if` the author wrote on one line stays inline.
    let source = "val inlineIf = (n: Int32): Int32 => if n == 0 then 1 else 2\n";
    let out = fmt(source);
    assert_eq!(out, "val inlineIf = (n: Int32): Int32 => if n == 0 then 1 else 2\n", "Rule A author-inline if changed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule A inline not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleB_author_newline_body_stays_on_own_line() {
    // Rule B: a function whose body the author put on a NEW line keeps it on its own
    // indented line, not collapsed onto the `=> body` single line.
    let source = "val fail = (msg: String): Failure =>\n  return { \"type\": \"failure\", \"error\": msg }\n";
    let out = fmt(source);
    let expected = "val fail = (msg: String): Failure =>\n  return { \"type\": \"failure\", \"error\": msg }\n";
    assert_eq!(out, expected, "Rule B author-newline body collapsed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule B not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleB_author_inline_body_stays_inline() {
    // Rule B: a function whose body the author wrote inline after `=>` stays inline.
    let source = "val fail = (msg: String): Failure => { \"type\": \"failure\", \"error\": msg }\n";
    let out = fmt(source);
    assert_eq!(out, "val fail = (msg: String): Failure => { \"type\": \"failure\", \"error\": msg }\n", "Rule B author-inline body changed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule B inline not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleC_author_multiline_2chain_stays_multiline() {
    // Rule C: a 2-call chain the author broke across lines stays multiline.
    let source = "import { range, map, reduce } from \"std/array\"\nimport { toString, length } from \"std/string\"\nval totalLen = range(0, n)\n  .map(i => \"item-${toString(i)}\")\n  .reduce(0, (acc, s) => acc + length(s))\n";
    let out = fmt(source);
    let expected = "val totalLen = range(0, n)\n  .map(i => \"item-${toString(i)}\")\n  .reduce(0, (acc, s) => acc + length(s))";
    assert!(out.contains(expected), "Rule C author-multiline 2-chain collapsed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule C not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleC_author_inline_2chain_stays_inline() {
    // Rule C: a 2-call chain the author wrote inline (that fits) stays inline.
    let source = "import { range, map, reduce } from \"std/array\"\nval a = range(0, n).map(f).reduce(0, g)\n";
    let out = fmt(source);
    assert!(out.contains("val a = range(0, n).map(f).reduce(0, g)"), "Rule C author-inline 2-chain changed:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule C inline not idempotent:\n{}", out);
}

#[test]
fn test_fmt_ruleC_over_two_chain_always_multiline() {
    // Rule C / Rule 1: a chain with >2 calls is ALWAYS multiline even if written inline.
    let source = "import { range, map, filter, reduce } from \"std/array\"\nval t = range(0, n).map(x => x).filter(x => x > 0).reduce(0, (a, b) => a + b)\n";
    let out = fmt(source);
    let expected = "val t = range(0, n)\n  .map(x => x)\n  .filter(x => x > 0)\n  .reduce(0, (a, b) => a + b)";
    assert!(out.contains(expected), "Rule C >2 chain not multiline:\n{}", out);
    assert_eq!(out, fmt(&out), "Rule C >2 not idempotent:\n{}", out);
}

#[test]
fn test_fmt_overbudget_test_lambda_keeps_name_on_call_line() {
    // An over-80 `test("long name", () => [ … ])` must NOT fully-split the arg list (which
    // would strand the name on its own line and lose `=> [`). The lambda's array body breaks
    // instead, keeping the name + `=>` on the call line.
    let long = "n".repeat(60);
    // Single-element body → `=> [` collapse with `])` close.
    let single = format!(
        "import {{ test, expect, toBe, suite }} from \"std/test\"\nval s = suite(\"x\", [test(\"{}\", () => [expect(f(1)).toBe(5)])])\n",
        long
    );
    let so = fmt(&single);
    assert!(so.contains(&format!("test(\"{}\", () => [", long)), "name/=> [ left the call line:\n{}", so);
    assert!(so.contains("\n  ])"), "single-element close should be `])`:\n{}", so);
    assert!(!so.contains("\n    () =>"), "arg list should NOT fully-split:\n{}", so);
    assert_eq!(so, fmt(&so), "not idempotent:\n{}", so);

    // Multi-element body → `=>` then body on its own line, `)` dedented.
    let multi = format!(
        "import {{ test, expect, toBe, suite }} from \"std/test\"\nval s = suite(\"x\", [test(\"{}\", () => [expect(f(1)).toBe(5), expect(f(2)).toBe(9)])])\n",
        long
    );
    let mo = fmt(&multi);
    assert!(mo.contains(&format!("test(\"{}\", () =>", long)), "name/=> left the call line:\n{}", mo);
    assert_eq!(mo, fmt(&mo), "multi not idempotent:\n{}", mo);
}

#[test]
fn test_fmt_opt_in_match_alignment() {
    // Opt-in: a match whose `=>` the author column-aligned stays aligned, with padding
    // recomputed from the FORMATTED head widths (so string-key shorthand reflow is fine).
    let source = "val f = (s: AnyVal): String =>\n  return match s\n    has { \"circle\" } when big => \"a\"\n    has { \"rect\" }            => \"bb\"\n    else                      => \"c\"\n";
    let out = fmt(source);
    // Pull the three arm lines (indented, no `val`) and check the `=>` byte offset matches.
    let arrow_cols: Vec<usize> = out
        .lines()
        .filter(|l| l.contains("=>") && (l.contains("has") || l.trim_start().starts_with("else")))
        .map(|l| l.find("=>").unwrap())
        .collect();
    assert_eq!(arrow_cols.len(), 3, "expected 3 aligned arms:\n{}", out);
    assert!(
        arrow_cols.iter().all(|&c| c == arrow_cols[0]),
        "match `=>` not column-aligned: {:?}\n{}",
        arrow_cols,
        out
    );
    // The widest head `has { circle } when big` keeps exactly one space before `=>`.
    assert!(out.contains("has { circle } when big => \"a\""), "widest head not single-spaced:\n{}", out);
    assert_eq!(out, fmt(&out), "aligned match not idempotent:\n{}", out);

    // A single-spaced match stays single-spaced (no opt-in signal).
    let single = "val g = (s: AnyVal): String =>\n  return match s\n    has { \"circle\" } => \"a\"\n    has { \"rect\" } => \"bb\"\n    else => \"c\"\n";
    let so = fmt(single);
    assert!(so.contains("has { rect } => \"bb\""), "single-spaced match changed:\n{}", so);
    assert!(!so.contains("  => "), "single-spaced match got padded:\n{}", so);
    assert_eq!(so, fmt(&so), "single-spaced match not idempotent:\n{}", so);
}

#[test]
fn test_fmt_opt_in_trailing_comment_alignment() {
    // Opt-in: a val-run inside a function body with author-aligned trailing comments keeps
    // them aligned — the widest code part has one space, narrower ones are padded.
    let source = "val setup = (): Int32 =>\n  val a = 1       // first\n  val bb = 2      // second\n  val ccc = 3     // third\n  return a + bb + ccc\n";
    let out = fmt(source);
    let comment_cols: Vec<usize> = out
        .lines()
        .filter(|l| l.contains("//"))
        .map(|l| l.find("//").unwrap())
        .collect();
    assert_eq!(comment_cols.len(), 3, "expected 3 aligned comments:\n{}", out);
    assert!(
        comment_cols.iter().all(|&c| c == comment_cols[0]),
        "trailing comments not aligned: {:?}\n{}",
        comment_cols,
        out
    );
    // Widest code is `  val ccc = 3` — it keeps a single space before its `//`.
    assert!(out.contains("val ccc = 3 // third"), "widest member not single-spaced:\n{}", out);
    assert_eq!(out, fmt(&out), "aligned trailing comments not idempotent:\n{}", out);

    // Single-spaced trailing comments stay single-spaced.
    let single = "val setup = (): Int32 =>\n  val a = 1 // first\n  val bb = 2 // second\n  val ccc = 3 // third\n  return a + bb + ccc\n";
    let so = fmt(single);
    assert!(so.contains("val a = 1 // first"), "single-spaced trailing changed:\n{}", so);
    assert!(!so.contains("val a = 1  //"), "single-spaced trailing got padded:\n{}", so);
    assert_eq!(so, fmt(&so), "single-spaced trailing not idempotent:\n{}", so);
}

#[test]
fn test_fmt_opt_in_toplevel_trailing_alignment() {
    // Opt-in at TOP LEVEL (no enclosing function): an aligned val-run stays aligned.
    let source = "val a = 1       // first\nval bb = 2      // second\nval ccc = 3     // third\n";
    let out = fmt(source);
    let comment_cols: Vec<usize> = out
        .lines()
        .filter(|l| l.contains("//"))
        .map(|l| l.find("//").unwrap())
        .collect();
    assert_eq!(comment_cols.len(), 3, "expected 3 aligned top-level comments:\n{}", out);
    assert!(
        comment_cols.iter().all(|&c| c == comment_cols[0]),
        "top-level trailing comments not aligned: {:?}\n{}",
        comment_cols,
        out
    );
    assert!(out.contains("val ccc = 3 // third"), "widest top-level member not single-spaced:\n{}", out);
    assert_eq!(out, fmt(&out), "aligned top-level trailing not idempotent:\n{}", out);
}

#[test]
fn test_fmt_rule3_parser_rejects_trailing_commas() {
    // Rule 3 (parser half): a trailing comma in an array/object LITERAL is a parse error.
    let arr = parse_diagnostics("val x = [1, 2,]\n");
    assert!(arr.iter().any(|m| m.contains("trailing comma is not allowed in array")),
        "array trailing comma not rejected: {:?}", arr);
    let obj = parse_diagnostics("val o = { \"a\": 1, }\n");
    assert!(obj.iter().any(|m| m.contains("trailing comma is not allowed in object")),
        "object trailing comma not rejected: {:?}", obj);
    // A function call `f(x,)` (partial application, ADR-049) is STILL accepted.
    let call = parse_diagnostics("val g = f(x,)\n");
    assert!(call.is_empty(), "f(x,) partial application must stay valid: {:?}", call);
    // Non-trailing commas are fine.
    assert!(parse_diagnostics("val x = [1, 2, 3]\n").is_empty());
    assert!(parse_diagnostics("val o = { \"a\": 1, \"b\": 2 }\n").is_empty());
}

#[test]
fn test_fmt_preserves_partial_application_comma() {
    // BUG: the formatter never read the `partial` flag and dropped the trailing comma,
    // turning a partial application `add(1,)` into a different-typed full call `add(1)`.
    // That changes program meaning, violating the formatter's core invariant.
    // Single-line plain call.
    let out = fmt("val f = add(1,)\n");
    assert!(out.contains("add(1,)"), "dropped partial comma (Call); got:\n{}", out);
    assert!(parse_diagnostics(&out).is_empty(), "formatted output must re-parse: {:?}\n{}", parse_diagnostics(&out), out);
    // Single-line dot call.
    let outd = fmt("val f = x.add(1,)\n");
    assert!(outd.contains("add(1,)"), "dropped partial comma (DotCall); got:\n{}", outd);
    // Idempotent: re-formatting keeps the comma.
    assert_eq!(out, fmt(&out), "partial-comma format not idempotent:\n{}", out);
    // A normal (non-partial) call must NOT gain a spurious trailing comma.
    let plain = fmt("val f = add(1)\n");
    assert!(!plain.contains(",)"), "spurious trailing comma added; got:\n{}", plain);
}

#[test]
fn test_fmt_corpus_idempotent_and_comments_preserved() {
    // Corpus guard: format every stdlib/*.lin and examples/**/*.lin twice; pass1 must equal
    // pass2 (idempotency over the real corpus). Also assert that a single format does not
    // change the `//` count of any file (no comment loss).
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();

    let mut files: Vec<std::path::PathBuf> = Vec::new();
    // `docs-site/builder` is outside CI's fmt scope but exercises block-bodied `val` and
    // own-line comments inside `else if` Block branch bodies — the two bugs this guard now
    // covers. Its files use sibling imports, so they hit the idempotency + comment-count
    // checks (not the standalone type-check, which `is_self_contained` skips for them).
    for dir in ["stdlib", "examples", "docs-site/builder"] {
        let pattern = format!("{}/{}/**/*.lin", root.display(), dir);
        for entry in glob::glob(&pattern).unwrap().flatten() {
            if entry.components().any(|c| c.as_os_str() == ".lin-cache") {
                continue;
            }
            files.push(entry);
        }
    }
    assert!(files.len() > 50, "expected the corpus to have many files, found {}", files.len());

    let mut non_idempotent: Vec<String> = Vec::new();
    let mut comment_changed: Vec<String> = Vec::new();
    // Formatted output that no longer type-checks — the miscompile guard. Re-emitting the
    // AST drops parentheses and the generic `<T>` list; if the formatter doesn't restore
    // them the formatted file fails `lin check` (e.g. "Unknown type 'T'"). Idempotency
    // alone does NOT catch this — broken-but-stable output passes the checks above.
    let mut check_failed: Vec<String> = Vec::new();

    for path in &files {
        let src = std::fs::read_to_string(path).unwrap();
        let before = count_comments(&src);
        let pass1 = fmt(&src);
        let pass2 = fmt(&pass1);
        if pass1 != pass2 {
            non_idempotent.push(path.display().to_string());
        }
        let after = count_comments(&pass1);
        if before != after {
            comment_changed.push(format!("{} ({} -> {})", path.display(), before, after));
        }
        // Type-check the formatted text standalone. Only for SELF-CONTAINED files (no
        // relative/sibling imports) — a temp file in the workspace root resolves `std/...`
        // and `foreign` imports against the embedded stdlib, but not `./sibling` modules,
        // which would spuriously fail to resolve. All stdlib/*.lin are self-contained, so
        // the generics-critical code (map/filter/reduce/<T>) is fully covered; sibling-
        // importing example files rely on idempotency + the targeted run-equivalence test.
        if is_self_contained(&src) && lin_check_ok(path) && !lin_check_ok_source(&pass1) {
            check_failed.push(path.display().to_string());
        }
    }

    assert!(
        non_idempotent.is_empty(),
        "formatter not idempotent on corpus files: {:?}",
        non_idempotent
    );
    assert!(
        comment_changed.is_empty(),
        "comment count changed when formatting corpus files: {:?}",
        comment_changed
    );
    assert!(
        check_failed.is_empty(),
        "formatted output no longer type-checks (miscompile!) for: {:?}",
        check_failed
    );
}

/// Regression: when a multi-line record `type` declaration is collapsed to a single line on
/// pass 1, blank lines inside a following function's block body must still be preserved on
/// pass 2.  Root cause: for a block statement that is a DotCall/Call chain, `stmt.span().start`
/// points at the outermost operator token (`.for`, `(`), not the chain root.  The
/// blank-line-before check was therefore testing the line immediately above the operator rather
/// than the line above the first rendered character, silently dropping the blank on pass 2.
#[test]
fn test_fmt_blank_in_function_body_after_collapsed_type_is_idempotent() {
    // Pattern: multi-line record type that pass 1 collapses onto one line, followed by a
    // function whose block body has a blank line before the tail expression.  The blank must
    // survive a second format pass unchanged.
    let src = "export type ScanResults = {\n  \"bestArrivals\": Int32[],\n  \"kArrivals\": Int32[],\n  \"numStops\": Int32\n}\n\n//\n// Builds the initial ScanResults.\n//\nexport val createScanResults = (numStops: Int32): ScanResults =>\n  val bestArrivals: Int32[] = []\n  val round0: Int32[] = []\n\n  return bestArrivals\n";
    let pass1 = fmt(src);
    let pass2 = fmt(&pass1);
    assert_eq!(
        pass1, pass2,
        "formatter not idempotent: blank line before tail in function body was dropped on pass 2.\npass1:\n{pass1}\npass2:\n{pass2}"
    );
    // The blank between round0 and the tail must appear in pass1.
    assert!(
        pass1.contains("val round0: Int32[] = []\n\n  return bestArrivals"),
        "blank line between round0 and tail expression missing from pass1:\n{pass1}"
    );
}

#[test]
fn test_fmt_import_foreign_inner_comment_stays_inside_block() {
    // A leading comment attached to a binding INSIDE an `import foreign` block must remain
    // inside the block on re-format — it must NOT drift to module level after the block.
    let src = "import foreign \"lin-runtime\"\n  val lin_foo: (Int32) => Int32\n  // Comment for lin_bar.\n  val lin_bar: (Int64) => Int32\n";
    let formatted = fmt(src);
    assert_eq!(
        src, formatted,
        "import foreign block comment drifted out of the block.\nexpected:\n{src}\ngot:\n{formatted}"
    );
    // Must be idempotent.
    let pass2 = fmt(&formatted);
    assert_eq!(
        formatted, pass2,
        "formatter not idempotent on import foreign with inner comment.\npass1:\n{formatted}\npass2:\n{pass2}"
    );
}

#[test]
fn test_fmt_val_run_eq_alignment_preserved() {
    // When consecutive `val` statements have their `=` signs column-aligned by the author
    // (more than one space before `=`), the formatter must preserve that alignment across
    // a format pass — the extra padding must not be stripped.
    let src = "val N_MAPS  = 500\nval N_ITERS = 2000\n";
    let formatted = fmt(src);
    assert_eq!(
        src, formatted,
        "val run `=` alignment was stripped by the formatter.\nexpected:\n{src}\ngot:\n{formatted}"
    );
    // Must be idempotent.
    let pass2 = fmt(&formatted);
    assert_eq!(
        formatted, pass2,
        "formatter not idempotent on aligned val run.\npass1:\n{formatted}\npass2:\n{pass2}"
    );
}

#[test]
fn test_time_format_parse_from_iso() {
    // format (strftime, UTC), fromIso (ISO 8601 -> ms), parse (pattern -> ms), and graceful
    // Error on bad input. Expected timestamps bound as Int64 vals (a bare >Int32 literal in a
    // comparison would default to Int32 and truncate).
    let out = run(r#"import { format, fromIso, parse } from "std/time"
import { print } from "std/io"
import { toString } from "std/string"

print(format(1705314600000, "%Y-%m-%dT%H:%M:%S"))
print(format(1705314600000, "%a %B %d"))
print(toString(fromIso("2024-01-15T10:30:00Z")))
print(toString(fromIso("2024-01-15")))
print(toString(parse("15/01/2024 10:30", "%d/%m/%Y %H:%M")))
val a = fromIso("not a date")
print(a["type"])
val b = parse("bad", "%Y-%m-%d")
print(b["type"])
"#);
    assert_eq!(
        out,
        vec![
            "2024-01-15T10:30:00",
            "Mon January 15",
            "1705314600000",
            "1705276800000",
            "1705314600000",
            "error",
            "error",
        ]
    );
}

#[test]
fn test_fmt_intersection_roundtrips() {
    // The formatter must reproduce `A & B` (and three-way) exactly.
    assert_eq!(
        fmt("type T = A & B\n").trim(),
        "type T = A & B"
    );
    assert_eq!(
        fmt("type T = A & B & C\n").trim(),
        "type T = A & B & C"
    );
    // `&` binds tighter than `|`: `A & B | C` round-trips without spurious parens.
    assert_eq!(
        fmt("type T = A & B | C\n").trim(),
        "type T = A & B | C"
    );
}

#[test]
fn test_fmt_roundtrips_coalesce() {
    // The formatter must print `??` back faithfully, and keep parens around a parenthesised
    // logical RHS / right-nested `??` (ADR-005). Idempotent.
    let chain = "val r = a ?? b ?? 7\n";
    assert_eq!(fmt(chain), chain, "?? chain must round-trip");
    assert_eq!(fmt(&fmt(chain)), fmt(chain), "?? formatting must be idempotent");

    let paren_logical = "val q = w ?? (false || true)\n";
    assert_eq!(fmt(paren_logical), paren_logical, "parens around a logical RHS must survive");

    let right_nested = "val n = a ?? (b ?? 3)\n";
    assert_eq!(fmt(right_nested), right_nested, "right-nested ?? parens must survive");

    let with_eq = "val e = a ?? b == c\n";
    assert_eq!(fmt(with_eq), with_eq, "?? below == must round-trip without parens");
}

#[test]
fn test_fmt_coalesce_required_parens_round_trip() {
    // Regression: `??` is the LOOSEST binary rung, so when a `??` sub-expression is an operand of a
    // TIGHTER-binding operator the wrapping parens are SEMANTICALLY REQUIRED — dropping them changes
    // the parse (`(a ?? b) + 1` would reparse as `a ?? (b + 1)`). The formatter formerly stripped
    // them (it only descended into `BinaryOp` operands, never `Coalesce`), changing program meaning.
    // Every line below MUST keep its parens, exactly, and the formatting must be idempotent.
    let cases = [
        // arithmetic / comparison parents
        "val a = (m ?? 0) + 1\n",
        "val a = (m ?? 0) - 1\n",
        "val a = (m ?? 0) * 2\n",
        "val a = (m ?? 0) < 5\n",
        "val a = (m ?? 0) > 5\n",
        "val a = (m ?? 0) == 5\n",
        "val a = (m ?? 0) != 5\n",
        // logical parents (an unparenthesised `??`/`&&`/`||` mix is a parse error, so the parens
        // must survive)
        "val a = (m ?? false) && true\n",
        "val a = (m ?? false) || true\n",
        // unary / is / has parents (bind tighter than `??`)
        "val a = !(m ?? false)\n",
        "val a = (m ?? 0) is Int32\n",
        "val a = (m ?? z) has y\n",
        // `??` as a postfix base
        "val a = (m ?? other).field\n",
        // a `??` on BOTH sides of a tighter parent
        "val a = (m ?? 0) + (n ?? 1)\n",
    ];
    for src in cases {
        let out = fmt(src);
        assert_eq!(out, src, "required parens around a `??` operand must survive formatting");
        assert_eq!(fmt(&out), out, "?? required-parens formatting must be idempotent");
    }

    // And confirm we do NOT now over-parenthesise: a bare `??` (and a redundant-paren source) needs
    // no parens, and `??` as a TIGHTER child than its parent (`a + (b ?? c)` is the right operand of
    // `+`, but written that way it parses as `a + b ?? c`... which is actually `(a + b) ?? c`) — so
    // the canonical paren-free forms must stay paren-free.
    assert_eq!(fmt("val c = m ?? 0\n"), "val c = m ?? 0\n", "standalone `??` needs no parens");
    assert_eq!(fmt("val c = (m ?? 0)\n"), "val c = m ?? 0\n", "redundant outer parens are stripped");
}

#[test]
fn test_fmt_coalesce_run_equivalence() {
    // The gate that SHOULD have caught the required-parens bug: compile+run a program that mixes
    // `??` with `+`, `-`, `<`, `>`, `==`, `&&`, `||`, nested `??`, unary `!`, `is`, and `??` inside
    // string interpolation, BOTH before and after `lin fmt`. The runtime output must be identical —
    // i.e. the formatter must not have changed the parse of any load-bearing-parens `??` operand.
    let source = "import { print } from \"std/io\"\n\
val mi: { String: Int32 } = { \"a\": 5 }\n\
val mb: { String: Boolean } = { \"t\": true }\n\
val plus: Int32 = (mi[\"a\"] ?? 0) + 1\n\
val minus: Int32 = (mi[\"x\"] ?? 10) - 3\n\
val lt: Boolean = (mi[\"a\"] ?? 0) < 100\n\
val gt: Boolean = (mi[\"x\"] ?? 0) > 100\n\
val eq: Boolean = (mi[\"a\"] ?? 0) == 5\n\
val andL: Boolean = (mb[\"t\"] ?? false) && true\n\
val orL: Boolean = (mb[\"x\"] ?? false) || true\n\
val nested: Int32 = mi[\"x\"] ?? mi[\"a\"] ?? 9\n\
val notC: Boolean = !(mb[\"x\"] ?? false)\n\
val isC: Boolean = (mi[\"a\"] ?? 0) is Int32\n\
print(\"${plus} ${minus} ${lt} ${gt} ${eq} ${andL} ${orL} ${nested} ${notC} ${isC} ${(mi[\"a\"] ?? 0) + 100}\")\n";
    let formatted = fmt(source);
    let before = run(source);
    let after = run(&formatted);
    assert_eq!(
        before, after,
        "formatting changed the meaning of a `??` expression\nformatted:\n{}",
        formatted
    );
    // Idempotent re-format must also still run-equal.
    let reformatted = fmt(&formatted);
    assert_eq!(formatted, reformatted, "?? formatting not idempotent");
}

#[test]
fn test_fmt_expression_body_on_the_arrow_line_keeps_its_meaning() {
    // A single-expression body that starts on the `=>` line returns implicitly. Moving it onto an
    // indented line makes it a block body, so the move must bring a `return` with it.
    let source = "val f = (x: Int32) => match x\n  is Int32 => 2\n  else => 3\nval k = (x: Int32): Int32 => if x > 1 then\n    1\n  else\n    2\nval h = (xs: Int32[]) => xs.map(x =>\n  x + 1\n)\n";
    let out = fmt(source);
    assert!(out.contains("=>\n  return match x"), "match body lost its return:\n{}", out);
    assert!(out.contains("=>\n  return if x > 1 then"), "if body lost its return:\n{}", out);
    assert!(out.contains("=>\n  return xs.map("), "call body lost its return:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_expression_body_inside_parentheses_gets_no_return() {
    let out = fmt("val h = (xs: Int32[]) => xs.map(x =>\n  x + 1\n)\n");
    let out2 = fmt("val g = f(x =>\n  match x\n    is Int32 => 2\n    else => 3\n)\n");
    assert!(!out.contains("(x =>\n    return") && !out2.contains("return"), "{out}\n{out2}");
}

#[test]
fn test_fmt_keeps_own_line_comments_in_match_arms_with_return() {
    let source = "val n = (x: Int32): Int32 =>\n  match x\n    is Int32 =>\n      // before\n      return 2\n    // between\n    else =>\n      return 3\n";
    let out = fmt(source);
    assert_eq!(out, source, "comments in match arms were moved or lost:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_keeps_field_comments_in_an_inline_if_return_object() {
    let source = "val p = (c: Boolean) =>\n  if c then return {\n    // lead a\n    \"a\": 1, // note\n    \"b\": 2\n  }\n  return { \"a\": 0, \"b\": 0 }\n";
    let out = fmt(source);
    assert_eq!(out.matches("//").count(), 2, "field comments were dropped:\n{}", out);
    assert_eq!(out, fmt(&out), "not idempotent:\n{}", out);
}

#[test]
fn test_fmt_does_not_add_return_to_a_lambda_inside_an_object_or_array_literal() {
    let long = "if value < 0 then 0 - value else if value > 1000 then 1000 else value + 1000000 - 1000000";
    let src = format!(
        "val o = {{ \"absolute\": (value: Int32) => {long}, \"id\": (x: Int32) => x }}\nval a = [(value: Int32) => {long}, (x: Int32) => x]\n"
    );
    let out = fmt(&src);
    assert!(out.contains('\n') && !out.contains("return"), "{out}");
    assert_eq!(out, fmt(&out), "not idempotent:\n{out}");
}
