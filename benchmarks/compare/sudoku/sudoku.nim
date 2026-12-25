# sudoku.nim — plain backtracking over three sudoku puzzles.
# Prints "RESULT=<int>". See sudoku.lin for the definition.
import std/[sequtils, strutils]

const
  Reps = 270
  Puzzles = [
    "53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
    "..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
    "1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
  ]

proc parse(puzzle: string): seq[int32] =
  puzzle.mapIt(int32("123456789".find(it) + 1))

# Whether `digit` is in none of the row, column and box of `cell`.
proc allowed(grid: seq[int32], cell: int, digit: int32): bool =
  let row = cell div 9
  let col = cell mod 9
  for i in 0 ..< 9:
    let box = (row div 3 * 3 + i div 3) * 9 + col div 3 * 3 + i mod 3
    if grid[row * 9 + i] == digit or grid[i * 9 + col] == digit or grid[box] == digit:
      return false
  true

# Fills the empty cells from `start` onwards, taking back each digit that leads nowhere.
proc solve(grid: var seq[int32], start: int): bool =
  var cell = start
  while cell < 81 and grid[cell] != 0:
    inc cell
  if cell == 81:
    return true
  for digit in 1'i32 .. 9'i32:
    if allowed(grid, cell, digit):
      grid[cell] = digit
      if solve(grid, cell + 1):
        return true
      grid[cell] = 0
  false

var checksum = 0
for _ in 0 ..< Reps:
  for puzzle in Puzzles:
    var grid = parse(puzzle)
    if solve(grid, 0):
      var digest = 0
      for i, digit in grid:
        digest = (digest + digit * (i + 1)) mod 100003
      checksum = (checksum * 31 + digest) mod 100003
echo "RESULT=", checksum
