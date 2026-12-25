// sudoku.cs — plain backtracking over three sudoku puzzles.
// Prints "RESULT=<int>". See sudoku.lin for the definition.
using System;

static class Program
{
    const int REPS = 270;

    static readonly string[] PUZZLES =
    {
        "53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
        "..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
        "1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
    };

    static int[] Parse(string puzzle)
    {
        var grid = new int[puzzle.Length];
        for (int i = 0; i < puzzle.Length; i++) grid[i] = "123456789".IndexOf(puzzle[i]) + 1;
        return grid;
    }

    // Whether `digit` is in none of the row, column and box of `cell`.
    static bool Allowed(int[] grid, int cell, int digit)
    {
        int row = cell / 9;
        int col = cell % 9;
        for (int i = 0; i < 9; i++)
        {
            int box = (row / 3 * 3 + i / 3) * 9 + col / 3 * 3 + i % 3;
            if (grid[row * 9 + i] == digit || grid[i * 9 + col] == digit || grid[box] == digit) return false;
        }
        return true;
    }

    // Fills the empty cells from `from` onwards, taking back each digit that leads nowhere.
    static bool Solve(int[] grid, int from)
    {
        int cell = from;
        while (cell < 81 && grid[cell] != 0) cell++;
        if (cell == 81) return true;
        for (int digit = 1; digit <= 9; digit++)
        {
            if (!Allowed(grid, cell, digit)) continue;
            grid[cell] = digit;
            if (Solve(grid, cell + 1)) return true;
            grid[cell] = 0;
        }
        return false;
    }

    static void Main()
    {
        int checksum = 0;
        for (int r = 0; r < REPS; r++)
        {
            foreach (var puzzle in PUZZLES)
            {
                var grid = Parse(puzzle);
                if (!Solve(grid, 0)) continue;
                int digest = 0;
                for (int i = 0; i < grid.Length; i++) digest = (digest + grid[i] * (i + 1)) % 100003;
                checksum = (checksum * 31 + digest) % 100003;
            }
        }
        Console.WriteLine("RESULT=" + checksum);
    }
}
