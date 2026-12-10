// hashjoin.go — hash-map heavy: join an event stream against a customer table using
// integer-keyed and string-keyed maps with read-modify-write updates.
// Prints "RESULT=<int>". See hashjoin.lin for the definition.
package main

import (
	"fmt"
	"strconv"
)

const customerCount = 60000
const events = 32000000

func next(s int64) int64 { return (s * 16807) % 2147483647 }

func main() {
	customers := make(map[int32]int32)
	for i := int32(0); i < customerCount; i++ {
		customers[i*5+1] = i % 16
	}

	totals := make(map[string]int64)
	misses := make(map[int32]int32)
	var state int64 = 5

	for e := 0; e < events; e++ {
		state = next(state)
		id := int32(state % 300000)
		amount := (state / 1000) % 1000
		if _, ok := customers[id]; ok {
			totals["c"+strconv.Itoa(int(id))] += amount
		} else {
			misses[id%1024]++
		}
	}

	var result int64 = 0
	for i := int32(0); i < customerCount; i++ {
		id := i*5 + 1
		t, ok := totals["c"+strconv.Itoa(int(id))]
		if ok {
			result += t * (int64(customers[id]) + 1)
		}
	}
	for b := int32(0); b < 1024; b++ {
		if m, ok := misses[b]; ok {
			result += int64(m) * (int64(b) + 1)
		}
	}

	fmt.Printf("RESULT=%d\n", result)
}
