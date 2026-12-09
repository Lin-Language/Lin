# pipeline.py — range -> map -> filter -> reduce, materializing each stage
# (list(map(...)) / list(filter(...)) so no lazy fusion). Prints "RESULT=<int>".
N = 20000000
REPS = 40


def main():
    total = 0
    for r in range(REPS):
        a = list(range(r, r + N))
        b = list(map(lambda x: x * 2, a))
        c = list(filter(lambda x: x % 3 == 0, b))
        for x in c:
            total += x
    print(f"RESULT={total}")


if __name__ == "__main__":
    main()
