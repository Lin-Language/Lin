// bytecode.java — stack-machine VM over an array of a tagged-union instruction type,
// dispatched once per executed instruction with an instanceof chain (a pattern
// switch compiles to an invokedynamic type switch that is ~2x slower here). Prints "RESULT=<int>".
public class bytecode {
    static final long N = 80_000_000L;

    sealed interface Ins permits Push, Load, Store, Add, Sub, Mul, ModC, Jnz, Halt {}
    record Push(long v) implements Ins {}
    record Load(int slot) implements Ins {}
    record Store(int slot) implements Ins {}
    record Add() implements Ins {}
    record Sub() implements Ins {}
    record Mul() implements Ins {}
    record ModC(long m) implements Ins {}
    record Jnz(int target) implements Ins {}
    record Halt() implements Ins {}

    public static void main(String[] args) {
        Ins[] program = {
            new Push(N),
            new Store(0),
            new Push(0),
            new Store(1),
            new Load(1),
            new Load(0),
            new Load(0),
            new Mul(),
            new Add(),
            new Push(7),
            new Add(),
            new ModC(1000003),
            new Store(1),
            new Load(0),
            new Push(1),
            new Sub(),
            new Store(0),
            new Load(0),
            new Jnz(4),
            new Halt(),
        };

        long[] stack = new long[16];
        long[] locals = new long[4];
        int pc = 0;
        int sp = 0;
        long steps = 0;
        boolean running = true;

        while (running) {
            Ins ins = program[pc];
            pc++;
            steps++;
            if (ins instanceof Push p) {
                stack[sp] = p.v();
                sp++;
            } else if (ins instanceof Load l) {
                stack[sp] = locals[l.slot()];
                sp++;
            } else if (ins instanceof Store s) {
                sp--;
                locals[s.slot()] = stack[sp];
            } else if (ins instanceof Add) {
                sp--;
                stack[sp - 1] += stack[sp];
            } else if (ins instanceof Sub) {
                sp--;
                stack[sp - 1] -= stack[sp];
            } else if (ins instanceof Mul) {
                sp--;
                stack[sp - 1] *= stack[sp];
            } else if (ins instanceof ModC m) {
                stack[sp - 1] %= m.m();
            } else if (ins instanceof Jnz j) {
                sp--;
                if (stack[sp] > 0) pc = j.target();
            } else {
                running = false;
            }
        }

        long result = locals[1] * 1000000007L + steps;
        System.out.println("RESULT=" + result);
    }
}
