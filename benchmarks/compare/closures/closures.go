// closures.go — closure-heavy event pipeline: capturing closures stored in a struct
// inside a slice, folded by a user-defined higher-order func and composed into one
// nested closure. Prints "RESULT=<int>". See closures.lin for the definition.
package main

import "fmt"

const events = 1500000
const handlerCount = 16
const m int64 = 1000003

type handler struct {
	kind int32
	run  func(int64) int64
}

func makeHandler(kind int32, k int64) handler {
	var run func(int64) int64
	switch kind {
	case 0:
		run = func(x int64) int64 { return (x + k) % m }
	case 1:
		run = func(x int64) int64 { return (x * (k + 1)) % m }
	case 2:
		run = func(x int64) int64 {
			if x%2 == 0 {
				return x / 2
			}
			return (3*x + k) % m
		}
	default:
		run = func(x int64) int64 { return (x*x + k) % m }
	}
	return handler{kind: kind, run: run}
}

func applyAll(handlers []handler, x int64) int64 {
	acc := x
	for _, h := range handlers {
		acc = h.run(acc)
	}
	return acc
}

func compose(f, g func(int64) int64) func(int64) int64 {
	return func(x int64) int64 { return f(g(x)) }
}

func main() {
	handlers := make([]handler, 0, handlerCount)
	for i := int64(0); i < handlerCount; i++ {
		handlers = append(handlers, makeHandler(int32(i%4), i+1))
	}

	chain := func(x int64) int64 { return x }
	for _, h := range handlers {
		chain = compose(chain, h.run)
	}

	var state int64 = 7
	var total int64 = 0
	for e := 0; e < events; e++ {
		state = (state * 16807) % 2147483647
		x := state % m
		total += applyAll(handlers, x) + chain(x)
	}
	fmt.Printf("RESULT=%d\n", total)
}
