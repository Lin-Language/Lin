// bytecode.rs — stack-machine VM over an array of a tagged-union instruction enum,
// matched once per executed instruction. Prints "RESULT=<int>".
// See bytecode.lin for the program and the RESULT definition.
const N: i64 = 80_000_000;

enum Ins {
    Push(i64),
    Load(usize),
    Store(usize),
    Add,
    Sub,
    Mul,
    ModC(i64),
    Jnz(usize),
    Halt,
}

fn main() {
    let program: Vec<Ins> = vec![
        Ins::Push(N),
        Ins::Store(0),
        Ins::Push(0),
        Ins::Store(1),
        Ins::Load(1),
        Ins::Load(0),
        Ins::Load(0),
        Ins::Mul,
        Ins::Add,
        Ins::Push(7),
        Ins::Add,
        Ins::ModC(1000003),
        Ins::Store(1),
        Ins::Load(0),
        Ins::Push(1),
        Ins::Sub,
        Ins::Store(0),
        Ins::Load(0),
        Ins::Jnz(4),
        Ins::Halt,
    ];

    let mut stack = [0i64; 16];
    let mut locals = [0i64; 4];
    let mut pc: usize = 0;
    let mut sp: usize = 0;
    let mut steps: i64 = 0;
    let mut running = true;

    while running {
        let ins = &program[pc];
        pc += 1;
        steps += 1;
        match ins {
            Ins::Push(v) => {
                stack[sp] = *v;
                sp += 1;
            }
            Ins::Load(slot) => {
                stack[sp] = locals[*slot];
                sp += 1;
            }
            Ins::Store(slot) => {
                sp -= 1;
                locals[*slot] = stack[sp];
            }
            Ins::Add => {
                sp -= 1;
                stack[sp - 1] += stack[sp];
            }
            Ins::Sub => {
                sp -= 1;
                stack[sp - 1] -= stack[sp];
            }
            Ins::Mul => {
                sp -= 1;
                stack[sp - 1] *= stack[sp];
            }
            Ins::ModC(m) => {
                stack[sp - 1] %= *m;
            }
            Ins::Jnz(target) => {
                sp -= 1;
                if stack[sp] > 0 {
                    pc = *target;
                }
            }
            Ins::Halt => running = false,
        }
    }

    let result = locals[1] * 1000000007 + steps;
    println!("RESULT={}", result);
}
