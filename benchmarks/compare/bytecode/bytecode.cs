// bytecode.cs — stack-machine VM over an array of tagged instructions, matched once
// per executed instruction. The instruction is a tagged struct (opcode + one operand),
// the C# counterpart of Rust's enum stored by value in a Vec. Prints "RESULT=<int>".
using System;

static class Program
{
    const long N = 80_000_000;

    enum Op : byte { Push, Load, Store, Add, Sub, Mul, ModC, Jnz, Halt }

    struct Ins
    {
        public Op Op;
        public long Arg;
        public Ins(Op op, long arg) { Op = op; Arg = arg; }
    }

    static void Main()
    {
        Ins[] program =
        {
            new Ins(Op.Push, N),
            new Ins(Op.Store, 0),
            new Ins(Op.Push, 0),
            new Ins(Op.Store, 1),
            new Ins(Op.Load, 1),
            new Ins(Op.Load, 0),
            new Ins(Op.Load, 0),
            new Ins(Op.Mul, 0),
            new Ins(Op.Add, 0),
            new Ins(Op.Push, 7),
            new Ins(Op.Add, 0),
            new Ins(Op.ModC, 1000003),
            new Ins(Op.Store, 1),
            new Ins(Op.Load, 0),
            new Ins(Op.Push, 1),
            new Ins(Op.Sub, 0),
            new Ins(Op.Store, 0),
            new Ins(Op.Load, 0),
            new Ins(Op.Jnz, 4),
            new Ins(Op.Halt, 0),
        };

        var stack = new long[16];
        var locals = new long[4];
        int pc = 0;
        int sp = 0;
        long steps = 0;
        bool running = true;

        while (running)
        {
            Ins ins = program[pc];
            pc++;
            steps++;
            switch (ins.Op)
            {
                case Op.Push:
                    stack[sp] = ins.Arg;
                    sp++;
                    break;
                case Op.Load:
                    stack[sp] = locals[(int)ins.Arg];
                    sp++;
                    break;
                case Op.Store:
                    sp--;
                    locals[(int)ins.Arg] = stack[sp];
                    break;
                case Op.Add:
                    sp--;
                    stack[sp - 1] += stack[sp];
                    break;
                case Op.Sub:
                    sp--;
                    stack[sp - 1] -= stack[sp];
                    break;
                case Op.Mul:
                    sp--;
                    stack[sp - 1] *= stack[sp];
                    break;
                case Op.ModC:
                    stack[sp - 1] %= ins.Arg;
                    break;
                case Op.Jnz:
                    sp--;
                    if (stack[sp] > 0) pc = (int)ins.Arg;
                    break;
                default:
                    running = false;
                    break;
            }
        }

        long result = locals[1] * 1000000007 + steps;
        Console.WriteLine("RESULT=" + result);
    }
}
