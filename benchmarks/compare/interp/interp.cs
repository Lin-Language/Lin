// interp.cs — arithmetic expression interpreter (tokenize -> recursive-descent
// parse -> tree-walking eval) over 8 fixed expressions, REPS times. Same grammar and
// AST shape as the other ports, long truncating division. Prints exactly one stdout
// line "RESULT=<int>".
//
// Parameters (identical across all languages): REPS=600000 over 8 fixed exprs.
using System;
using System.Collections.Generic;

static class Program
{
    const long REPS = 600000;

    static readonly string[] EXPRS =
    {
        "2 + 3 * 4",
        "(2 + 3) * 4",
        "100 / 5 / 2",
        "2 * (3 + (4 - 1)) * 2",
        "1 + 2 + 3 + 4 + 5 + 6",
        "((8 - 2) * (4 + 1)) / 3",
        "9 * 9 - 8 * 7 + 6",
        "1000 - 7 * (11 + 13) / 2",
    };

    const byte TNum = 0, TOp = 1, TLParen = 2, TRParen = 3;

    struct Tok
    {
        public byte Kind;
        public long Num;
        public byte Op;
    }

    abstract class Ast { }

    sealed class Num : Ast
    {
        public readonly long Value;
        public Num(long v) { Value = v; }
    }

    sealed class BinOp : Ast
    {
        public readonly byte Op;
        public readonly Ast Left, Right;
        public BinOp(byte op, Ast l, Ast r) { Op = op; Left = l; Right = r; }
    }

    static bool IsDigit(char c) { return c >= '0' && c <= '9'; }

    static List<Tok> Tokenize(string src)
    {
        int n = src.Length;
        var toks = new List<Tok>();
        int i = 0;
        while (i < n)
        {
            char c = src[i];
            if (c == ' ' || c == '\t' || c == '\n' || c == '\r')
            {
                i++;
            }
            else if (IsDigit(c))
            {
                long v = 0;
                while (i < n && IsDigit(src[i]))
                {
                    v = v * 10 + (src[i] - '0');
                    i++;
                }
                toks.Add(new Tok { Kind = TNum, Num = v });
            }
            else if (c == '(')
            {
                toks.Add(new Tok { Kind = TLParen });
                i++;
            }
            else if (c == ')')
            {
                toks.Add(new Tok { Kind = TRParen });
                i++;
            }
            else
            {
                toks.Add(new Tok { Kind = TOp, Op = (byte)c });
                i++;
            }
        }
        return toks;
    }

    static (Ast, int) ParseFactor(List<Tok> toks, int pos)
    {
        if (pos < toks.Count && toks[pos].Kind == TNum)
            return (new Num(toks[pos].Num), pos + 1);
        var (inner, p) = ParseExpr(toks, pos + 1);
        return (inner, p + 1);
    }

    static (Ast, int) ParseTerm(List<Tok> toks, int pos)
    {
        var (left, p) = ParseFactor(toks, pos);
        while (p < toks.Count && toks[p].Kind == TOp && (toks[p].Op == (byte)'*' || toks[p].Op == (byte)'/'))
        {
            byte op = toks[p].Op;
            var (right, q) = ParseFactor(toks, p + 1);
            left = new BinOp(op, left, right);
            p = q;
        }
        return (left, p);
    }

    static (Ast, int) ParseExpr(List<Tok> toks, int pos)
    {
        var (left, p) = ParseTerm(toks, pos);
        while (p < toks.Count && toks[p].Kind == TOp && (toks[p].Op == (byte)'+' || toks[p].Op == (byte)'-'))
        {
            byte op = toks[p].Op;
            var (right, q) = ParseTerm(toks, p + 1);
            left = new BinOp(op, left, right);
            p = q;
        }
        return (left, p);
    }

    static long EvalNode(Ast node)
    {
        if (node is Num num) return num.Value;
        var b = (BinOp)node;
        long x = EvalNode(b.Left);
        long y = EvalNode(b.Right);
        switch ((char)b.Op)
        {
            case '+': return x + y;
            case '-': return x - y;
            case '*': return x * y;
            default: return x / y;
        }
    }

    static long Eval1(string src)
    {
        var (node, _) = ParseExpr(Tokenize(src), 0);
        return EvalNode(node);
    }

    static void Main()
    {
        long total = 0;
        for (long r = 0; r < REPS; r++)
        {
            for (int i = 0; i < EXPRS.Length; i++) total += Eval1(EXPRS[i]);
        }
        Console.WriteLine("RESULT=" + total);
    }
}
