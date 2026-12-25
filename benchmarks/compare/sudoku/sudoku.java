// sudoku.java — plain backtracking over three sudoku puzzles.
// Prints "RESULT=<int>". See sudoku.lin for the definition.
public class sudoku {
    static final int REPS = 270;

    static final String[] PUZZLES = {
        "53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
        "..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
        "1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
    };

    static int[] parse(String puzzle) {
        return puzzle.chars().map(c -> "123456789".indexOf(c) + 1).toArray();
    }

    // Whether `digit` is in none of the row, column and box of `cell`.
    static boolean allowed(int[] grid, int cell, int digit) {
        int row = cell / 9;
        int col = cell % 9;
        for (int i = 0; i < 9; i++) {
            int box = (row / 3 * 3 + i / 3) * 9 + col / 3 * 3 + i % 3;
            if (grid[row * 9 + i] == digit || grid[i * 9 + col] == digit || grid[box] == digit) {
                return false;
            }
        }
        return true;
    }

    // Fills the empty cells from `from` onwards, taking back each digit that leads nowhere.
    static boolean solve(int[] grid, int from) {
        int cell = from;
        while (cell < 81 && grid[cell] != 0) {
            cell++;
        }
        if (cell == 81) {
            return true;
        }
        for (int digit = 1; digit <= 9; digit++) {
            if (allowed(grid, cell, digit)) {
                grid[cell] = digit;
                if (solve(grid, cell + 1)) {
                    return true;
                }
                grid[cell] = 0;
            }
        }
        return false;
    }

    public static void main(String[] args) {
        int checksum = 0;
        for (int r = 0; r < REPS; r++) {
            for (String puzzle : PUZZLES) {
                int[] grid = parse(puzzle);
                if (solve(grid, 0)) {
                    int digest = 0;
                    for (int i = 0; i < grid.length; i++) {
                        digest = (digest + grid[i] * (i + 1)) % 100003;
                    }
                    checksum = (checksum * 31 + digest) % 100003;
                }
            }
        }
        System.out.println("RESULT=" + checksum);
    }
}
