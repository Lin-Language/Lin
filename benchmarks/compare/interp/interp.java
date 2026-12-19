// interp.java — arithmetic expression interpreter (tokenize -> recursive-descent
// parse -> tree-walking eval) over 8 fixed expressions, REPS times.
// Prints exactly one stdout line "RESULT=<int>".
import java.util.ArrayList;

public class interp {
    static final int REPS = 600000;
    static final String[] EXPRS = {
        "2 + 3 * 4",
        "(2 + 3) * 4",
        "100 / 5 / 2",
        "2 * (3 + (4 - 1)) * 2",
        "1 + 2 + 3 + 4 + 5 + 6",
        "((8 - 2) * (4 + 1)) / 3",
        "9 * 9 - 8 * 7 + 6",
        "1000 - 7 * (11 + 13) / 2",
    };

    sealed interface Tok permits Num, Op, LParen, RParen {}
    record Num(long v) implements Tok {}
    record Op(char op) implements Tok {}
    record LParen() implements Tok {}
    record RParen() implements Tok {}
    static final LParen LPAREN = new LParen();
    static final RParen RPAREN = new RParen();

    sealed interface Ast permits Lit, BinOp {}
    record Lit(long v) implements Ast {}
    record BinOp(char op, Ast l, Ast r) implements Ast {}

    static ArrayList<Tok> tokenize(String src) {
        int n = src.length();
        ArrayList<Tok> toks = new ArrayList<>();
        int i = 0;
        while (i < n) {
            char c = src.charAt(i);
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r') {
                i++;
            } else if (c >= '0' && c <= '9') {
                int start = i;
                while (i < n && src.charAt(i) >= '0' && src.charAt(i) <= '9') i++;
                toks.add(new Num(Long.parseLong(src, start, i, 10)));
            } else if (c == '(') {
                toks.add(LPAREN);
                i++;
            } else if (c == ')') {
                toks.add(RPAREN);
                i++;
            } else {
                toks.add(new Op(c));
                i++;
            }
        }
        return toks;
    }

    static final class Parser {
        final ArrayList<Tok> toks;
        int pos;

        Parser(ArrayList<Tok> toks) {
            this.toks = toks;
        }

        Tok at(int p) {
            return p < toks.size() ? toks.get(p) : null;
        }

        Ast factor() {
            if (at(pos) instanceof Num n) {
                pos++;
                return new Lit(n.v());
            }
            pos++;
            Ast inner = expr();
            pos++;
            return inner;
        }

        Ast term() {
            Ast left = factor();
            while (at(pos) instanceof Op o && (o.op() == '*' || o.op() == '/')) {
                pos++;
                Ast right = factor();
                left = new BinOp(o.op(), left, right);
            }
            return left;
        }

        Ast expr() {
            Ast left = term();
            while (at(pos) instanceof Op o && (o.op() == '+' || o.op() == '-')) {
                pos++;
                Ast right = term();
                left = new BinOp(o.op(), left, right);
            }
            return left;
        }
    }

    static long eval(Ast node) {
        return switch (node) {
            case Lit l -> l.v();
            case BinOp b -> {
                long x = eval(b.l());
                long y = eval(b.r());
                yield switch (b.op()) {
                    case '+' -> x + y;
                    case '-' -> x - y;
                    case '*' -> x * y;
                    default -> x / y;
                };
            }
        };
    }

    static long eval1(String src) {
        return eval(new Parser(tokenize(src)).expr());
    }

    public static void main(String[] args) {
        long total = 0;
        for (int r = 0; r < REPS; r++) {
            for (String e : EXPRS) total += eval1(e);
        }
        System.out.println("RESULT=" + total);
    }
}
