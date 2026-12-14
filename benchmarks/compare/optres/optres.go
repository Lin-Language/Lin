// optres.go — optional values as (value, ok) and results as (value, error), returned
// from small functions, forwarded through a second function and checked on every
// iteration. Prints "RESULT=<int>". See optres.lin for the definition.
package main

import (
	"errors"
	"fmt"
)

const events = 150000000
const m int64 = 1000003

var errDivZero = errors.New("division by zero")

func halve(x int64) (int64, bool) {
	if x%2 == 0 {
		return x / 2, true
	}
	return 0, false
}

func divide(a, b int64) (int64, error) {
	if b == 0 {
		return 0, errDivZero
	}
	return a / b, nil
}

func addOne(v int64, err error) (int64, error) {
	if err != nil {
		return 0, err
	}
	return v + 1, nil
}

func main() {
	var state int64 = 99
	var sumA, sumB, misses, errs int64

	for e := 0; e < events; e++ {
		state = (state * 16807) % 2147483647
		x := state % m
		first, ok := halve(x)
		var second int64
		if ok {
			second, ok = halve(first)
		}
		if ok {
			sumA += second
		} else {
			misses++
		}
		r, err := addOne(divide(x, x%7))
		if err != nil {
			errs++
		} else {
			sumB += r
		}
	}

	result := sumA + sumB + misses*1000003 + errs*1000000007
	fmt.Printf("RESULT=%d\n", result)
}
