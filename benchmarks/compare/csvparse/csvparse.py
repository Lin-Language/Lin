# csvparse.py — string processing: build a CSV document with f-strings and join, split
# it into lines and fields, parse integers, scan a field with ord() and build output
# strings. Prints "RESULT=<int>". See csvparse.lin for the definition.
ROWS = 20000
ROUNDS = 300
P = 1000000007


def nxt(s):
    return (s * 16807) % 2147483647


def main():
    state = 31
    total = 0

    for _ in range(ROUNDS):
        lines = []
        for i in range(ROWS):
            s1 = nxt(state)
            s2 = nxt(s1)
            s3 = nxt(s2)
            state = s3
            lines.append(f"{i},item{s1 % 1000},{s2 % 97},{s3 % 10007}")
        text = "\n".join(lines)

        for line in text.split("\n"):
            f = line.split(",")
            id_ = int(f[0])
            name = f[1]
            qp = int(f[2]) * int(f[3])
            h = 0
            for ch in name:
                h = (h * 31 + ord(ch)) % P
            out = f"{name}:{qp}"
            total = (total + h + qp + 3 * len(out) + id_) % P

    print(f"RESULT={total}")


if __name__ == "__main__":
    main()
