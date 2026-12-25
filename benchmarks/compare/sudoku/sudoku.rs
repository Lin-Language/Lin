// sudoku.rs — plain backtracking over three sudoku puzzles.
// Prints "RESULT=<int>". See sudoku.lin for the definition.
const REPS: i32 = 270;

const PUZZLES: [&str; 3] = [
    "53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
    "..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
    "1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
];

fn parse(puzzle: &str) -> Vec<i32> {
    puzzle
        .chars()
        .map(|c| "123456789".find(c).map_or(0, |at| at as i32 + 1))
        .collect()
}

// Whether `digit` is in none of the row, column and box of `cell`.
fn allowed(grid: &[i32], cell: usize, digit: i32) -> bool {
    let row = cell / 9;
    let col = cell % 9;
    (0..9).all(|i| {
        let pos = (row / 3 * 3 + i / 3) * 9 + col / 3 * 3 + i % 3;
        grid[row * 9 + i] != digit && grid[i * 9 + col] != digit && grid[pos] != digit
    })
}

// Fills the empty cells from `from` onwards, taking back each digit that leads nowhere.
fn solve(grid: &mut [i32], from: usize) -> bool {
    let Some(cell) = (from..81).find(|&i| grid[i] == 0) else {
        return true;
    };
    (1..10).any(|digit| {
        if !allowed(grid, cell, digit) {
            return false;
        }
        grid[cell] = digit;
        if solve(grid, cell + 1) {
            return true;
        }
        grid[cell] = 0;
        false
    })
}

fn main() {
    let mut checksum: i64 = 0;
    for _ in 0..REPS {
        for puzzle in PUZZLES {
            let mut grid = parse(puzzle);
            if solve(&mut grid, 0) {
                let digest = grid
                    .iter()
                    .enumerate()
                    .fold(0i64, |acc, (i, &digit)| (acc + digit as i64 * (i as i64 + 1)) % 100003);
                checksum = (checksum * 31 + digest) % 100003;
            }
        }
    }
    println!("RESULT={}", checksum);
}
