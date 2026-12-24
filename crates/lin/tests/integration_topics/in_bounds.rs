use super::*;

const HEAD: &str = r#"import { print } from "std/io"
import { while, for, range } from "std/iter"
import { length, push, pop } from "std/array"
"#;

/// The bounds tests left in `f`, the function under test, of `body`.
fn checks_in_f(body: &str) -> usize {
    let ir = build_ir(&format!("{HEAD}{body}"));
    let f = ir_function(&ir, "f");
    assert!(!f.is_empty(), "no function f:\n{ir}");
    f.lines().filter(|l| l.trim_start().starts_with("br i1 %") && l.contains("_oob")).count()
}

#[test]
fn the_usual_index_loops_need_no_bounds_check() {
    let loops = [
        // guard at the top of an `if`
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i < length(xs) then\n      s = s + xs[i]\n      i = i + 1\n      return true\n    return false)\n  return s\nprint(f([1, 2, 3]))\n",
        // early return
        "val f = (xs: String[]): String =>\n  var i = 0\n  var s = \"\"\n  while(() =>\n    if i >= length(xs) then return false\n    s = \"${s}${xs[i]}\"\n    i = i + 1\n    return true)\n  return s\nprint(f([\"6\"]))\n",
        // `<= length - 1`, `i + 1 <`, `k >= length - 1`
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i <= length(xs) - 1 then\n      s = s + xs[i]\n      i = i + 1\n      return true\n    return false)\n  var j = 0\n  while(() =>\n    if j + 1 < length(xs) then\n      s = s + xs[j] * xs[j + 1]\n      j = j + 1\n      return true\n    return false)\n  var k = 0\n  while(() =>\n    if k >= length(xs) - 1 then return false\n    s = s + xs[k + 1]\n    k = k + 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // two lists, one index
        "val f = (xs: Int32[], ys: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i < length(xs) && i < length(ys) then\n      s = s + xs[i] * ys[i]\n      i = i + 1\n      return true\n    return false)\n  return s\nprint(f([1, 2, 3], [4, 5]))\n",
        // half-open binary search
        "val f = (xs: Int32[]): Int32 =>\n  var lo = 0\n  var hi = length(xs)\n  while(() =>\n    if lo >= hi then return false\n    val mid = lo + (hi - lo) / 2\n    if xs[mid] < 5 then\n      lo = mid + 1\n    else\n      hi = mid\n    return true)\n  return lo\nprint(f([1, 2, 3, 5, 8]))\n",
        // downwards
        "val f = (xs: Int32[]): Int32 =>\n  var i = length(xs) - 1\n  var s = 0\n  while(() =>\n    if i < 0 then return false\n    s = s * 10 + xs[i]\n    i = i - 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // Int64 and UInt32 counters
        "val f = (xs: Int32[]): Int32 =>\n  var i: Int64 = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    s = s + xs[i]\n    i = i + 1\n    return true)\n  var u: UInt32 = 0\n  while(() =>\n    if u >= length(xs) then return false\n    s = s + xs[u]\n    u = u + 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // two pointers over record lists, pushing to a third
        "type E = { \"at\": Int32 }\nval f = (a: E[], b: E[]): E[] =>\n  val out: E[] = []\n  var i = 0\n  var j = 0\n  while(() =>\n    if i >= length(a) || j >= length(b) then return false\n    if a[i][\"at\"] <= b[j][\"at\"] then\n      out.push(a[i])\n      i = i + 1\n    else\n      out.push(b[j])\n      j = j + 1\n    return true)\n  range(i, length(a)).for(k => out.push(a[k]))\n  return out\nprint(length(f([{ \"at\": 1 }], [{ \"at\": 2 }])))\n",
    ];
    for body in loops {
        assert_eq!(checks_in_f(body), 0, "{body}");
        assert_eq!(run(&format!("{HEAD}{body}")).len(), 1, "{body}");
    }
}

/// Each of these reads or writes outside its list, so dropping the check would not fault.
#[test]
fn an_index_that_can_leave_its_list_keeps_the_check() {
    let cases = [
        // the list shrinks between the guard and the read, through another name
        "val f = (xs: Int32[], ys: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    ys.pop()\n    s = s + xs[i]\n    i = i + 1\n    return true)\n  return s\nval l: Int32[] = [1, 2, 3]\nprint(f(l, l))\n",
        // through a function
        "val cut = (xs: Int32[]): Null =>\n  xs.pop()\n  return null\nval f = (xs: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    cut(xs)\n    s = s + xs[i]\n    i = i + 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // through a closure
        "val f = (xs: Int32[]): Int32 =>\n  val cut = (): Null =>\n    xs.pop()\n    return null\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    cut()\n    s = s + xs[i]\n    i = i + 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // a length taken before the list shrank
        "val f = (xs: Int32[]): Int32 =>\n  val n = length(xs)\n  xs.pop()\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= n then return false\n    s = s + xs[i]\n    i = i + 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // a condition tested before the list shrank
        "val f = (xs: Int32[]): Int32 =>\n  var i = 2\n  val inside = i < length(xs)\n  xs.pop()\n  if inside then return xs[i]\n  return 0\nprint(f([1, 2, 3]))\n",
        // the variable holds another list by the time of the read
        "val f = (a: Int32[], b: Int32[]): Int32 =>\n  var xs = a\n  var i = 1\n  if i < length(xs) then\n    xs = b\n    return xs[i]\n  return 0\nprint(f([1, 2, 3], [1]))\n",
        // the counter is written by a closure
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  val jump = (): Null =>\n    i = 7\n    return null\n  if i < length(xs) then\n    jump()\n    return xs[i]\n  return 0\nprint(f([1, 2, 3]))\n",
        // moved after the guard
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    i = i + 1\n    s = s + xs[i]\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // one too far
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i <= length(xs) then\n      s = s + xs[i]\n      i = i + 1\n      return true\n    return false)\n  return s\nprint(f([1, 2, 3]))\n",
        // the guard is on the other list
        "val f = (xs: Int32[], ys: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    s = s + ys[i]\n    i = i + 1\n    return true)\n  return s\nprint(f([1, 2, 3], [1]))\n",
        // only one of the two indices has to be inside
        "val f = (a: Int32[], b: Int32[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(a) && i >= length(b) then return false\n    s = s + a[i]\n    i = i + 1\n    return true)\n  return s\nprint(f([1], [1, 2, 3]))\n",
        // below zero
        "val f = (xs: Int32[]): Int32 =>\n  var i = 1\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    s = s + xs[i]\n    i = i - 1\n    return true)\n  return s\nprint(f([1, 2, 3]))\n",
        // an unsigned counter wraps below zero
        "val f = (xs: Int32[]): Int32 =>\n  var u: UInt32 = 0\n  if u < length(xs) then\n    u = u - 1\n    return xs[u]\n  return 0\nprint(f([1, 2, 3]))\n",
        // the counter wraps past its type's end
        "val f = (xs: Int32[], by: Int32): Int32 =>\n  var i = 1\n  if i < length(xs) then\n    i = i + by\n    return xs[i]\n  return 0\nprint(f([1, 2, 3], 2147483647))\n",
        // a binary search closed at the wrong end
        "val f = (xs: Int32[]): Int32 =>\n  var lo = 0\n  var hi = length(xs)\n  while(() =>\n    if lo > hi then return false\n    val mid = lo + (hi - lo) / 2\n    if xs[mid] < 100 then\n      lo = mid + 1\n    else\n      hi = mid - 1\n    return true)\n  return lo\nprint(f([1, 2, 3]))\n",
        // a write
        "val f = (xs: Int32[]): Int32 =>\n  var i = 0\n  while(() =>\n    if i > length(xs) then return false\n    xs[i] = i\n    i = i + 1\n    return true)\n  return xs[0]\nprint(f([1, 2, 3]))\n",
        // records and strings are read by other paths
        "type E = { \"at\": Int32 }\nval f = (xs: E[], ys: String[]): Int32 =>\n  var i = 0\n  var s = 0\n  while(() =>\n    if i >= length(xs) then return false\n    print(ys[i])\n    s = s + xs[i][\"at\"]\n    i = i + 1\n    return true)\n  return s\nprint(f([{ \"at\": 1 }, { \"at\": 2 }], [\"a\"]))\n",
    ];
    for body in cases {
        let err = run_expecting_fault(&format!("{HEAD}{body}"));
        assert!(err.contains("out of bounds"), "{body}\n{err}");
    }
}
