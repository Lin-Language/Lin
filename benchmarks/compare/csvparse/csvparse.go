// csvparse.go — string processing: build a CSV document with Sprintf and Join, split
// it into lines and fields, parse integers, scan a field byte by byte and build output
// strings. Prints "RESULT=<int>". See csvparse.lin for the definition.
package main

import (
	"fmt"
	"strconv"
	"strings"
)

const rows = 20000
const rounds = 300
const p int64 = 1000000007

func next(s int64) int64 { return (s * 16807) % 2147483647 }

func main() {
	var state int64 = 31
	var total int64 = 0

	for r := 0; r < rounds; r++ {
		lines := make([]string, 0, rows)
		for i := 0; i < rows; i++ {
			s1 := next(state)
			s2 := next(s1)
			s3 := next(s2)
			state = s3
			lines = append(lines, fmt.Sprintf("%d,item%d,%d,%d", i, s1%1000, s2%97, s3%10007))
		}
		text := strings.Join(lines, "\n")

		for _, line := range strings.Split(text, "\n") {
			f := strings.Split(line, ",")
			id, _ := strconv.ParseInt(f[0], 10, 64)
			name := f[1]
			qty, _ := strconv.ParseInt(f[2], 10, 64)
			price, _ := strconv.ParseInt(f[3], 10, 64)
			qp := qty * price
			var h int64 = 0
			for k := 0; k < len(name); k++ {
				h = (h*31 + int64(name[k])) % p
			}
			out := name + ":" + strconv.FormatInt(qp, 10)
			total = (total + h + qp + 3*int64(len(out)) + id) % p
		}
	}

	fmt.Printf("RESULT=%d\n", total)
}
