# bytecode.py — stack-machine VM over a list of tagged instruction dicts, dispatched
# on "op" once per executed instruction. Prints "RESULT=<int>".
# See bytecode.lin for the program and the RESULT definition.
N = 80000000


def main():
    program = [
        {"op": "push", "arg": N},
        {"op": "store", "slot": 0},
        {"op": "push", "arg": 0},
        {"op": "store", "slot": 1},
        {"op": "load", "slot": 1},
        {"op": "load", "slot": 0},
        {"op": "load", "slot": 0},
        {"op": "mul"},
        {"op": "add"},
        {"op": "push", "arg": 7},
        {"op": "add"},
        {"op": "mod", "arg": 1000003},
        {"op": "store", "slot": 1},
        {"op": "load", "slot": 0},
        {"op": "push", "arg": 1},
        {"op": "sub"},
        {"op": "store", "slot": 0},
        {"op": "load", "slot": 0},
        {"op": "jnz", "target": 4},
        {"op": "halt"},
    ]

    stack = [0] * 16
    local = [0] * 4
    pc = 0
    sp = 0
    steps = 0
    running = True

    while running:
        ins = program[pc]
        pc += 1
        steps += 1
        op = ins["op"]
        if op == "push":
            stack[sp] = ins["arg"]
            sp += 1
        elif op == "load":
            stack[sp] = local[ins["slot"]]
            sp += 1
        elif op == "store":
            sp -= 1
            local[ins["slot"]] = stack[sp]
        elif op == "add":
            sp -= 1
            stack[sp - 1] = stack[sp - 1] + stack[sp]
        elif op == "sub":
            sp -= 1
            stack[sp - 1] = stack[sp - 1] - stack[sp]
        elif op == "mul":
            sp -= 1
            stack[sp - 1] = stack[sp - 1] * stack[sp]
        elif op == "mod":
            stack[sp - 1] = stack[sp - 1] % ins["arg"]
        elif op == "jnz":
            sp -= 1
            if stack[sp] > 0:
                pc = ins["target"]
        elif op == "halt":
            running = False

    print(f"RESULT={local[1] * 1000000007 + steps}")


if __name__ == "__main__":
    main()
