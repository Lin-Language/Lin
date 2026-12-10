# closures.py — closure-heavy event pipeline: capturing closures stored in dicts
# inside a list, folded by a user-defined higher-order function and composed into
# one nested closure. Prints "RESULT=<int>". See closures.lin for the definition.
from functools import reduce

EVENTS = 1500000
HANDLERS = 16
M = 1000003


def make_handler(kind, k):
    if kind == 0:
        run = lambda x: (x + k) % M
    elif kind == 1:
        run = lambda x: (x * (k + 1)) % M
    elif kind == 2:
        run = lambda x: x // 2 if x % 2 == 0 else (3 * x + k) % M
    else:
        run = lambda x: (x * x + k) % M
    return {"kind": kind, "run": run}


def apply_all(handlers, x):
    return reduce(lambda acc, h: h["run"](acc), handlers, x)


def compose(f, g):
    return lambda x: f(g(x))


def main():
    handlers = [make_handler(i % 4, i + 1) for i in range(HANDLERS)]
    chain = reduce(lambda acc, h: compose(acc, h["run"]), handlers, lambda x: x)

    state = 7
    total = 0
    for _ in range(EVENTS):
        state = (state * 16807) % 2147483647
        x = state % M
        total += apply_all(handlers, x) + chain(x)
    print(f"RESULT={total}")


if __name__ == "__main__":
    main()
