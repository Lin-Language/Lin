// sudoku.go — plain backtracking over three sudoku puzzles.
// Prints "RESULT=<int>". See sudoku.lin for the definition.
package main

import (
	"fmt"
	"strings"
)

const reps = 270

var puzzles = []string{
	"53..7....6..195....98....6.8...6...34..8.3..17...2...6.6....28....419..5....8..79",
	"..9748...7.........2.1.9.....7...24..64.1.59..98...3.....8.3.2.........6...2759..",
	"1..92....524.1...........7..5...81.2.........4.27...9..6...........3.945....71..6",
}

func parse(puzzle string) []int32 {
	grid := make([]int32, len(puzzle))
	for i, c := range puzzle {
		grid[i] = int32(strings.IndexRune("123456789", c) + 1)
	}
	return grid
}

// Whether digit is in none of the row, column and box of cell.
func allowed(grid []int32, cell int, digit int32) bool {
	row, col := cell/9, cell%9
	for i := 0; i < 9; i++ {
		box := (row/3*3+i/3)*9 + col/3*3 + i%3
		if grid[row*9+i] == digit || grid[i*9+col] == digit || grid[box] == digit {
			return false
		}
	}
	return true
}

// Fills the empty cells from `from` onwards, taking back each digit that leads nowhere.
func solve(grid []int32, from int) bool {
	cell := from
	for cell < 81 && grid[cell] != 0 {
		cell++
	}
	if cell == 81 {
		return true
	}
	for digit := int32(1); digit <= 9; digit++ {
		if allowed(grid, cell, digit) {
			grid[cell] = digit
			if solve(grid, cell+1) {
				return true
			}
			grid[cell] = 0
		}
	}
	return false
}

func main() {
	checksum := 0
	for r := 0; r < reps; r++ {
		for _, puzzle := range puzzles {
			grid := parse(puzzle)
			if solve(grid, 0) {
				digest := 0
				for i, digit := range grid {
					digest = (digest + int(digit)*(i+1)) % 100003
				}
				checksum = (checksum*31 + digest) % 100003
			}
		}
	}
	fmt.Printf("RESULT=%d\n", checksum)
}
