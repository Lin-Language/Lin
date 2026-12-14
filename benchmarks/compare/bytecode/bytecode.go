// bytecode.go — stack-machine VM over a slice of tagged instruction values (an
// interface with one struct type per instruction), type-switched once per executed
// instruction. Prints "RESULT=<int>". See bytecode.lin for the program and RESULT.
package main

import "fmt"

const n int64 = 80000000

type ins interface{}

type push struct{ arg int64 }
type load struct{ slot int }
type store struct{ slot int }
type add struct{}
type sub struct{}
type mul struct{}
type modc struct{ arg int64 }
type jnz struct{ target int }
type halt struct{}

func main() {
	program := []ins{
		push{n},
		store{0},
		push{0},
		store{1},
		load{1},
		load{0},
		load{0},
		mul{},
		add{},
		push{7},
		add{},
		modc{1000003},
		store{1},
		load{0},
		push{1},
		sub{},
		store{0},
		load{0},
		jnz{4},
		halt{},
	}

	var stack [16]int64
	var locals [4]int64
	pc := 0
	sp := 0
	var steps int64 = 0
	running := true

	for running {
		in := program[pc]
		pc++
		steps++
		switch v := in.(type) {
		case push:
			stack[sp] = v.arg
			sp++
		case load:
			stack[sp] = locals[v.slot]
			sp++
		case store:
			sp--
			locals[v.slot] = stack[sp]
		case add:
			sp--
			stack[sp-1] += stack[sp]
		case sub:
			sp--
			stack[sp-1] -= stack[sp]
		case mul:
			sp--
			stack[sp-1] *= stack[sp]
		case modc:
			stack[sp-1] %= v.arg
		case jnz:
			sp--
			if stack[sp] > 0 {
				pc = v.target
			}
		case halt:
			running = false
		}
	}

	result := locals[1]*1000000007 + steps
	fmt.Printf("RESULT=%d\n", result)
}
