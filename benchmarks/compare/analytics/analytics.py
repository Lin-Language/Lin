# analytics.py — record-array analytics: partition, sort, slice, group-by and min-by
# over a list of row dicts, each stage materialising a new list or dict.
# Prints "RESULT=<int>". See analytics.lin for the definition.
ROWS = 60000
ROUNDS = 600
TOP = 500


def nxt(s):
    return (s * 16807) % 2147483647


def main():
    rows = []
    state = 2024
    for i in range(ROWS):
        s1 = nxt(state)
        s2 = nxt(s1)
        s3 = nxt(s2)
        s4 = nxt(s3)
        state = s4
        rows.append(
            {
                "id": i,
                "region": f"r{s1 % 16}",
                "qty": (s2 % 50) + 1,
                "price": (s3 % 100000) + 100,
                "score": s4 % 100,
            }
        )

    total = 0
    for r in range(ROUNDS):
        t = (r * 7) % 100
        hi = [row for row in rows if row["score"] >= t]
        lo = [row for row in rows if row["score"] < t]

        top = sorted(hi, key=lambda row: row["price"] * 100000 + row["id"])[:TOP]
        top_sum = sum(row["qty"] * row["price"] for row in top)

        groups = {}
        for row in lo:
            groups.setdefault(row["region"], []).append(row)
        group_acc = 0
        for g in groups.values():
            group_acc += len(g) * 31 + min(row["price"] for row in g)

        best = min(hi, key=lambda row: row["qty"] * 100000 + row["id"])
        total += top_sum + group_acc + best["id"]

    print(f"RESULT={total}")


if __name__ == "__main__":
    main()
