// sudoku.js — plain backtracking over three sudoku puzzles.
// Prints "RESULT=<int>". See sudoku.lin for the definition. All intermediates are < 2^53.
'use strict';

const REPS = 270;

const PUZZLES = [
  '53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79',
  '..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..',
  '1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6',
];

function parse(puzzle) {
  return Int32Array.from(puzzle, (c) => '123456789'.indexOf(c) + 1);
}

// Whether `digit` is in none of the row, column and box of `cell`.
function allowed(grid, cell, digit) {
  const row = (cell / 9) | 0;
  const col = cell % 9;
  for (let i = 0; i < 9; i++) {
    const box = (((row / 3) | 0) * 3 + ((i / 3) | 0)) * 9 + ((col / 3) | 0) * 3 + (i % 3);
    if (grid[row * 9 + i] === digit || grid[i * 9 + col] === digit || grid[box] === digit) return false;
  }
  return true;
}

// Fills the empty cells from `from` onwards, taking back each digit that leads nowhere.
function solve(grid, from) {
  let cell = from;
  while (cell < 81 && grid[cell] !== 0) cell++;
  if (cell === 81) return true;
  for (let digit = 1; digit <= 9; digit++) {
    if (!allowed(grid, cell, digit)) continue;
    grid[cell] = digit;
    if (solve(grid, cell + 1)) return true;
    grid[cell] = 0;
  }
  return false;
}

let checksum = 0;
for (let r = 0; r < REPS; r++) {
  for (const puzzle of PUZZLES) {
    const grid = parse(puzzle);
    if (solve(grid, 0)) {
      const digest = grid.reduce((acc, digit, i) => (acc + digit * (i + 1)) % 100003, 0);
      checksum = (checksum * 31 + digest) % 100003;
    }
  }
}
console.log(`RESULT=${checksum}`);
