// analytics.go — record-array analytics: partition, sort, take, group-by and min-by
// over a slice of row pointers, each stage materialising a new slice or map.
// Prints "RESULT=<int>". See analytics.lin for the definition.
package main

import (
	"fmt"
	"sort"
)

const rowCount = 60000
const rounds = 600
const top = 500

type row struct {
	id     int32
	region string
	qty    int32
	price  int64
	score  int32
}

func next(s int64) int64 { return (s * 16807) % 2147483647 }

func main() {
	rows := make([]*row, 0, rowCount)
	var state int64 = 2024
	for i := int32(0); i < rowCount; i++ {
		s1 := next(state)
		s2 := next(s1)
		s3 := next(s2)
		s4 := next(s3)
		state = s4
		rows = append(rows, &row{
			id:     i,
			region: fmt.Sprintf("r%d", s1%16),
			qty:    int32(s2%50) + 1,
			price:  s3%100000 + 100,
			score:  int32(s4 % 100),
		})
	}

	var total int64 = 0
	for r := int32(0); r < rounds; r++ {
		t := (r * 7) % 100
		var hi, lo []*row
		for _, rw := range rows {
			if rw.score >= t {
				hi = append(hi, rw)
			} else {
				lo = append(lo, rw)
			}
		}

		sorted := make([]*row, len(hi))
		copy(sorted, hi)
		sort.Slice(sorted, func(a, b int) bool {
			return sorted[a].price*100000+int64(sorted[a].id) < sorted[b].price*100000+int64(sorted[b].id)
		})
		n := top
		if len(sorted) < n {
			n = len(sorted)
		}
		var topSum int64 = 0
		for _, rw := range sorted[:n] {
			topSum += int64(rw.qty) * rw.price
		}

		groups := make(map[string][]*row)
		for _, rw := range lo {
			groups[rw.region] = append(groups[rw.region], rw)
		}
		var groupAcc int64 = 0
		for _, g := range groups {
			cheapest := g[0]
			for _, rw := range g[1:] {
				if rw.price < cheapest.price {
					cheapest = rw
				}
			}
			groupAcc += int64(len(g))*31 + cheapest.price
		}

		best := hi[0]
		for _, rw := range hi[1:] {
			if rw.qty*100000+rw.id < best.qty*100000+best.id {
				best = rw
			}
		}
		total += topSum + groupAcc + int64(best.id)
	}

	fmt.Printf("RESULT=%d\n", total)
}
