# Run and test your code

With a `.lin` file open:

- Click the **▶ Run** button in the editor title bar, press **Ctrl+F5**, or run
  **Lin: Run Lin File** from the Command Palette, to compile and execute it.
- Press **F5** (or pick **Debug Lin File** from the ▶ button's dropdown) to debug
  it with breakpoints — no `launch.json` needed.
- Use **Lin: Build** to produce a standalone native binary.
- Write tests in `*.test.lin` files using `std/test` and run them from the
  Testing view — each `test("...")` gets a gutter ▶ and a **Run Test** CodeLens.

```lin
import { expect, toBe, test, suite, run } from "std/test"

val s = suite("math", [
  test("adds", () => [
    expect(1 + 1).toBe(2)
  ])
])

run(s)
```
