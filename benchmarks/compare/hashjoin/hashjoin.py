# hashjoin.py — hash-map heavy: join an event stream against a customer table using
# int-keyed and str-keyed dicts with read-modify-write updates.
# Prints "RESULT=<int>". See hashjoin.lin for the definition.
CUSTOMERS = 60000
EVENTS = 32000000


def main():
    customers = {i * 5 + 1: i % 16 for i in range(CUSTOMERS)}
    totals = {}
    misses = {}
    state = 5

    for _ in range(EVENTS):
        state = (state * 16807) % 2147483647
        id_ = state % 300000
        amount = (state // 1000) % 1000
        if id_ in customers:
            key = f"c{id_}"
            totals[key] = totals.get(key, 0) + amount
        else:
            bucket = id_ % 1024
            misses[bucket] = misses.get(bucket, 0) + 1

    result = 0
    for i in range(CUSTOMERS):
        id_ = i * 5 + 1
        t = totals.get(f"c{id_}")
        if t is not None:
            result += t * (customers[id_] + 1)
    for b in range(1024):
        m = misses.get(b)
        if m is not None:
            result += m * (b + 1)

    print(f"RESULT={result}")


if __name__ == "__main__":
    main()
