# sudoku.py — plain backtracking over three sudoku puzzles.
# Prints "RESULT=<int>". See sudoku.lin for the definition.

REPS = 270

PUZZLES = [
    "53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
    "..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
    "1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
]


def parse(puzzle):
    return ["123456789".find(c) + 1 for c in puzzle]


def allowed(grid, cell, digit):
    """Whether `digit` is in none of the row, column and box of `cell`."""
    row, col = divmod(cell, 9)
    for i in range(9):
        box = (row // 3 * 3 + i // 3) * 9 + col // 3 * 3 + i % 3
        if grid[row * 9 + i] == digit or grid[i * 9 + col] == digit or grid[box] == digit:
            return False
    return True


def solve(grid, start):
    """Fills the empty cells from `start` onwards, taking back each digit that leads nowhere."""
    cell = next((i for i in range(start, 81) if grid[i] == 0), None)
    if cell is None:
        return True
    for digit in range(1, 10):
        if allowed(grid, cell, digit):
            grid[cell] = digit
            if solve(grid, cell + 1):
                return True
            grid[cell] = 0
    return False


def main():
    checksum = 0
    for _ in range(REPS):
        for puzzle in PUZZLES:
            grid = parse(puzzle)
            if solve(grid, 0):
                digest = 0
                for i, digit in enumerate(grid):
                    digest = (digest + digit * (i + 1)) % 100003
                checksum = (checksum * 31 + digest) % 100003
    print(f"RESULT={checksum}")


main()
