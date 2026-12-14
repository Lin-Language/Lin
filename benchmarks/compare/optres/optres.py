# optres.py — optional values as `int | None` and results as `int | error dict`,
# returned from small functions, forwarded through a second function and tested on
# every iteration. Prints "RESULT=<int>". See optres.lin for the definition.
EVENTS = 150000000
M = 1000003

DIV_ZERO = {"type": "error", "message": "division by zero"}


def halve(x):
    return x // 2 if x % 2 == 0 else None


def divide(a, b):
    return DIV_ZERO if b == 0 else a // b


def add_one(v):
    return v if v is DIV_ZERO else v + 1


def main():
    state = 99
    sum_a = 0
    sum_b = 0
    misses = 0
    errs = 0

    for _ in range(EVENTS):
        state = (state * 16807) % 2147483647
        x = state % M
        first = halve(x)
        second = halve(first) if first is not None else None
        if second is not None:
            sum_a += second
        else:
            misses += 1
        r = add_one(divide(x, x % 7))
        if r is DIV_ZERO:
            errs += 1
        else:
            sum_b += r

    print(f"RESULT={sum_a + sum_b + misses * 1000003 + errs * 1000000007}")


if __name__ == "__main__":
    main()
