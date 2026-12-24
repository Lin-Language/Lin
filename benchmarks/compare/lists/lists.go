// lists.go — everyday list and iteration operations over numbers, strings and records,
// and in-place edits of lists.
// Prints "RESULT=<int>". See lists.lin for the definition.
package main

import (
	"cmp"
	"fmt"
	"slices"
	"strconv"
	"strings"
)

const (
	reps         = 570
	shortCount   = 1000
	numberCount  = 5000
	wordCount    = 2000
	rounds       = 88
	particleN    = 50000
	productN     = 20000
	shortRecordN = 1000
	editReps     = 100
	editsPerList = 4
	sortedN      = 1000
	queueN       = 3000
)

var syllables = []string{"ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo"}

type Particle struct {
	id, x, y, weight, score int32
	alive                   bool
}

type Product struct {
	id             int32
	name, category string
	price, stock   int32
}

var state int64 = 4321

func draw(bound int32) int32 {
	state = (state * 16807) % 2147483647
	return int32(state % int64(bound))
}

func word() string {
	a := syllables[draw(8)]
	b := syllables[draw(8)]
	c := syllables[draw(8)]
	return a + b + c
}

func mix(h int64, v int32) int64 { return (h*31 + int64(v)) % 1000000007 }

func flag(b bool) int32 {
	if b {
		return 1
	}
	return 0
}

func sum(xs []int32) int32 {
	var s int32
	for _, x := range xs {
		s += x
	}
	return s
}

func find[T any](xs []T, pred func(T) bool) (T, bool) {
	for _, x := range xs {
		if pred(x) {
			return x, true
		}
	}
	var zero T
	return zero, false
}

func every[T any](xs []T, pred func(T) bool) bool {
	for _, x := range xs {
		if !pred(x) {
			return false
		}
	}
	return true
}

func unique[T comparable](xs []T) []T {
	seen := make(map[T]bool)
	var out []T
	for _, x := range xs {
		if !seen[x] {
			seen[x] = true
			out = append(out, x)
		}
	}
	return out
}

// Short lists

func shortChain(xs []int32, salt int32) int32 {
	var acc int32
	for _, x := range xs {
		if y := x*3 + salt; y%4 != 0 {
			acc += y
		}
	}
	return acc
}

func shortSearch(xs []int32, salt int32) int32 {
	anyLow := flag(slices.ContainsFunc(xs, func(x int32) bool { return (x+salt)%1000 < 100 }))
	allLow := flag(every(xs, func(x int32) bool { return (x+salt)%1000 < 900 }))
	first, ok := find(xs, func(x int32) bool { return (x+salt)%7 == 0 })
	if !ok {
		first = 1000
	}
	return anyLow + allLow*2 + first*4
}

func shortIndexed(xs []int32, salt int32) int32 {
	var acc, i int32
	for _, x := range xs {
		if (x+salt)%2 == 0 {
			i++
			acc += x * i
		}
	}
	return acc
}

func shortRotate(xs []int32, salt int32) int32 {
	cut := int(salt) % len(xs)
	rotated := slices.Concat(xs[cut:], xs[:cut])
	slices.Reverse(rotated)
	var acc int32
	for i, x := range rotated {
		acc += x * int32(i+1)
	}
	return acc
}

func shortLookup(xs []int32, salt int32) int32 {
	present := int32(slices.Index(xs, xs[int(salt)%len(xs)]))
	var absent int32
	if slices.Contains(xs, salt) {
		absent = 100
	}
	return present + absent
}

func shortStats(xs []int32, salt int32) int32 {
	part := xs[salt%4:]
	return slices.Min(part) + slices.Max(part)*1000 + sum(part)
}

func shortZip(xs []int32, salt int32) int32 {
	var acc int32
	for i, x := range xs {
		acc += (x*xs[len(xs)-1-i] + salt) % 1000
	}
	return acc
}

// Medium number lists

func refresh(base []int32, salt int32) []int32 {
	out := make([]int32, len(base))
	for i := range out {
		out[i] = (base[i]*7 + salt + int32(i)) % 10000
	}
	return out
}

func chain(xs []int32, salt int32) int32 {
	var acc int32
	for _, x := range xs {
		y := x + salt
		if y%3 == 0 {
			acc = (acc + y) % 1000003
		}
	}
	return acc
}

func filterIndexed(xs []int32, salt int32) int32 {
	var acc, i int32
	for _, x := range xs {
		if (x+salt)%5 < 3 {
			acc += (x + i) % 1000
			i++
		}
	}
	return acc
}

func forIndexed(xs []int32, salt int32) int32 {
	var acc int32
	for i, x := range xs {
		acc = (acc + x*int32(i%7+1) + salt) % 1000003
	}
	return acc
}

func search(xs []int32, salt int32) int32 {
	var acc int32
	for k := int32(0); k < 8; k++ {
		stop := int(salt*37+k*631) % len(xs)
		var value int32
		for i, x := range xs {
			if i >= stop && x%2 == 0 {
				value = x
				break
			}
		}
		anyBig := flag(slices.ContainsFunc(xs, func(x int32) bool { return x > 9990-k*10 }))
		allSmall := flag(every(xs, func(x int32) bool { return x < 9000+salt+k*100 }))
		acc += value + anyBig*3 + allSmall*5
	}
	none := flag(slices.ContainsFunc(xs, func(x int32) bool { return x < 0 }))
	all := flag(every(xs, func(x int32) bool { return x >= 0 }))
	return acc + none*7 + all*11
}

func stats(xs []int32) int32 { return sum(xs) + slices.Min(xs)*3 + slices.Max(xs)*5 }

func sortNumbers(xs []int32, salt int32) int32 {
	off := salt % 100
	sorted := slices.Clone(xs[off : off+1000])
	slices.SortStableFunc(sorted, func(a, b int32) int {
		return cmp.Compare((a*13+salt)%10007, (b*13+salt)%10007)
	})
	return sorted[0] + sorted[500]*3 + sorted[999]*7
}

func distinctNumbers(xs []int32, salt int32) int32 {
	reduced := make([]int32, len(xs))
	for i, x := range xs {
		reduced[i] = x % (500 + salt)
	}
	distinct := unique(reduced)
	return int32(len(distinct))*10000 + distinct[len(distinct)-1]
}

func zipNumbers(a, b []int32) int32 {
	var acc int32
	for i := range min(len(a), len(b)) {
		acc += (a[i] + b[i]*3) % 1000
	}
	return acc
}

func windows(xs []int32, salt int32) int32 {
	var sliding, chunked int32
	head := xs[:1000+salt%100]
	for i := 0; i+8 <= len(head); i++ {
		w := head[i : i+8]
		sliding += w[0] + w[7]*3
	}
	for c := range slices.Chunk(xs, int(8+salt%9)) {
		chunked += sum(c) % 1000
	}
	return sliding + chunked
}

func rearrange(a, b []int32, salt int32) int32 {
	cut := int(salt*4) % len(a)
	joined := slices.Concat(a[cut:], b[:cut])
	back := slices.Clone(joined)
	slices.Reverse(back)
	middle := back[1000:3000]
	return middle[salt] + back[0]*3 + int32(len(joined))*7
}

func lookup(xs []int32, salt int32) int32 {
	var acc int32
	for k := int32(0); k < 16; k++ {
		target := 10000 + k
		if k%2 == 0 {
			target = xs[int(salt*53+k*311)%len(xs)]
		}
		acc += int32(slices.Index(xs, target)) + 1
	}
	return acc
}

// Strings

func joinWords(ws []string, salt int32) int32 {
	var parts []string
	suffix := "-" + strconv.Itoa(int(salt))
	for i, w := range ws {
		if (int32(i)+salt)%3 != 0 {
			parts = append(parts, w+suffix)
		}
	}
	line := strings.Join(parts, ",")
	return int32(len(line))*100 + int32(line[int(salt*7)%len(line)])
}

func sortWords(ws []string, salt int32) int32 {
	sorted := unique(ws[salt : salt+500])
	slices.Sort(sorted)
	return int32(len(sorted))*1000 + int32(sorted[int(salt)%len(sorted)][0]) + int32(sorted[len(sorted)-1][2])
}

func searchWords(ws []string, salt int32) int32 {
	var acc int32
	for k := int32(0); k < 8; k++ {
		target := ws[int(salt*29+k*233)%len(ws)]
		prefix := strconv.Itoa(int(target[0] % 10))
		acc += int32(slices.Index(ws, target))
		var size int32
		for i, w := range ws {
			if int32(i) > k*200 && strings.HasPrefix(w, syllables[(salt+k)%8]) {
				size = int32(len(w))
				break
			}
		}
		digits := flag(slices.ContainsFunc(ws, func(w string) bool { return strings.Contains(w, prefix) }))
		long := flag(every(ws, func(w string) bool { return len(w) == 6 }))
		acc += size + digits*3 + long*5
	}
	return acc
}

func expandWords(ws []string, salt int32) int32 {
	var expanded []string
	for i, w := range ws {
		if (int32(i)+salt)%4 == 0 {
			expanded = append(expanded, w, w+"s")
		} else {
			expanded = append(expanded, w)
		}
	}
	var acc int32
	for i, w := range expanded {
		acc = (acc + int32(len(w))*int32(i%5+1)) % 1000003
	}
	return acc
}

// Records

func buildParticles(rows []Particle, salt int32) []Particle {
	out := make([]Particle, len(rows))
	for i, p := range rows {
		out[i] = Particle{int32(i), (p.x + salt) % 10000, p.y, p.weight, 0, (int32(i)+salt)%7 != 0}
	}
	return out
}

func sumX(rows []Particle, salt int32) int32 {
	acc := salt
	for _, p := range rows {
		acc = (acc + p.x) % 1000003
	}
	return acc
}

func weighted(rows []Particle, salt int32) int32 {
	var acc int32
	for _, p := range rows {
		if p.alive {
			acc = (acc + p.x*p.weight + p.y + salt) % 1000003
		}
	}
	return acc
}

func extremes(rows []Particle, salt int32) int32 {
	low := slices.MinFunc(rows, func(a, b Particle) int {
		return cmp.Compare((a.x+salt)%10000*100000+a.id, (b.x+salt)%10000*100000+b.id)
	})
	high := slices.MaxFunc(rows, func(a, b Particle) int {
		return cmp.Compare(a.weight*100000+a.id, b.weight*100000+b.id)
	})
	return low.id + high.id*3
}

func totalWeight(rows []Particle) int32 {
	var s int32
	for _, p := range rows {
		s += p.weight
	}
	return s + int32(len(rows))
}

func selected(rows []Particle, salt int32) int32 {
	var picked []Particle
	for _, p := range rows {
		if p.alive && p.x > salt*5 {
			picked = append(picked, p)
		}
	}
	return totalWeight(picked)
}

func searchParticles(rows []Particle, salt int32) int32 {
	var acc int32
	for k := int32(0); k < 4; k++ {
		wanted := (salt*41 + k*12503) % int32(len(rows))
		found, _ := find(rows, func(p Particle) bool { return p.id == wanted })
		heavy := flag(slices.ContainsFunc(rows, func(p Particle) bool { return p.weight > 98 && p.x > 9000+k*200+salt%100 }))
		inRange := flag(every(rows, func(p Particle) bool { return p.x < 9999-k && p.weight > 0 }))
		acc += found.x + heavy*3 + inRange*5
	}
	return acc
}

func sortParticles(rows []Particle, salt int32) int32 {
	off := int(salt*7) % (len(rows) - 2000)
	sorted := slices.Clone(rows[off : off+2000])
	slices.SortStableFunc(sorted, func(a, b Particle) int {
		return cmp.Compare(a.x*100000+a.id, b.x*100000+b.id)
	})
	var acc int32
	for i, p := range sorted[:50] {
		acc = (acc + p.id*int32(i+1)) % 1000003
	}
	return acc
}

func moved(rows []Particle, salt int32) int32 {
	swapped := make([]Particle, 5000)
	for i, p := range rows[:5000] {
		swapped[i] = Particle{p.id, p.y, p.x, p.weight + salt%10, p.score, !p.alive}
	}
	return weighted(swapped, salt)
}

func split(rows []Particle, salt int32) int32 {
	var parts []Particle
	for _, p := range rows[:5000] {
		if p.alive {
			parts = append(parts, p, Particle{p.id, p.x / 2, p.y, 1, salt, false})
		}
	}
	return sumX(parts, salt) + int32(len(parts))
}

func shortRecords(lists [][]Particle, salt int32) int32 {
	var total int32
	for _, rows := range lists {
		var xw int32
		for _, p := range rows {
			xw += p.x + p.weight
		}
		id := int32(1)
		if hit, ok := find(rows, func(p Particle) bool { return (p.x+salt)%5 == 0 }); ok {
			id = hit.id
		}
		var kept []Particle
		for _, p := range rows {
			if p.alive {
				kept = append(kept, p)
			}
		}
		total = (total + xw + id + int32(len(kept))*7) % 1000003
	}
	return total
}

func update(rows []Particle, salt int32) {
	for i := range rows {
		p := &rows[i]
		p.score = (p.score + p.x + salt) % 100000
	}
}

func sumScore(rows []Particle) int32 {
	var acc int32
	for _, p := range rows {
		acc = (acc + p.score) % 1000003
	}
	return acc
}

func stockValue(rows []Product, salt int32) int32 {
	var acc int32
	for _, p := range rows {
		acc = (acc + p.price*p.stock + salt) % 1000003
	}
	return acc
}

func searchProducts(rows []Product, salt int32) int32 {
	wanted := rows[int(salt*17)%len(rows)].name
	found, _ := find(rows, func(p Product) bool { return p.name == wanted })
	cheap := flag(slices.ContainsFunc(rows, func(p Product) bool { return p.price < salt%3 }))
	named := flag(every(rows, func(p Product) bool { return len(p.name) == 6 }))
	return found.id + cheap*3 + named*5
}

func byCategory(rows []Product, salt int32) int32 {
	groups := make(map[string][]Product)
	for _, p := range rows {
		groups[p.category] = append(groups[p.category], p)
	}
	var acc int32
	for _, group := range groups {
		acc += int32(len(group)) + stockValue(group, salt)%10007
	}
	return acc
}

func labels(rows []Product, salt int32) int32 {
	var picked []Product
	for i, p := range rows {
		if (int32(i)+salt)%20 == 0 {
			picked = append(picked, p)
		}
	}
	parts := make([]string, len(picked))
	for i, p := range picked {
		parts[i] = strconv.Itoa(i) + ":" + p.name
	}
	text := strings.Join(parts, ";")
	return int32(len(text))*100 + int32(text[int(salt)%len(text)])
}

// Stacks, edits by index and queues

func brackets(xs []int32, salt int32) int32 {
	var open []int32
	var matched, unmatched int32
	for _, x := range xs {
		token := (x + salt) % 6
		if token < 3 {
			open = append(open, token)
			continue
		}
		ok := false
		if n := len(open); n > 0 {
			ok = open[n-1] == token-3
			open = open[:n-1]
		}
		if ok {
			matched++
		} else {
			unmatched++
		}
	}
	return matched*10000 + int32(len(open))*100 + unmatched
}

func undo(xs []int32, salt int32) int32 {
	var history []int32
	var total int32
	for _, x := range xs {
		if (x+salt)%4 == 0 {
			if n := len(history); n > 0 {
				total -= history[n-1]
				history = history[:n-1]
			}
		} else {
			history = append(history, x)
			total += x
		}
	}
	var top int32
	if n := len(history); n > 0 {
		top = history[n-1]
		history = history[:n-1]
	}
	return (total + top*7 + int32(len(history))) % 1000003
}

// editList removes and reinserts editsPerList items by index, then drops one.
func editList[T any](work []T, salt int, bump func(T, int) T) []T {
	for k := range editsPerList {
		i := (salt + k*5) % len(work)
		item := work[i]
		work = slices.Delete(work, i, i+1)
		work = slices.Insert(work, (salt*3+k*7)%len(work), bump(item, k))
	}
	i := salt % len(work)
	return slices.Delete(work, i, i+1)
}

func editNumbers(xs []int32, salt int32) int32 {
	work := editList(slices.Clone(xs), int(salt), func(item int32, k int) int32 { return item + int32(k) })
	return work[0] + work[int(salt)%len(work)]*3 + work[len(work)/2]*7
}

func editWords(ws []string, salt int32) int32 {
	work := editList(slices.Clone(ws), int(salt), func(item string, _ int) string { return item })
	return int32(work[0][1]) + int32(work[int(salt)%len(work)][3])*128 + int32(work[len(work)/2][5])*16384
}

func editParticles(rows []Particle, salt int32) int32 {
	work := editList(slices.Clone(rows), int(salt), func(item Particle, _ int) Particle { return item })
	at := int(salt) % len(work)
	return (work[0].id + work[at].x*3 + work[len(work)/2].id*7) % 1000003
}

func sortedInsert(xs []int32, salt int32) int32 {
	var sorted []int32
	for i := range sortedN {
		item := (xs[i]*7 + salt + int32(i)) % 10000
		at, _ := slices.BinarySearch(sorted, item)
		sorted = slices.Insert(sorted, at, item)
	}
	return sorted[0] + sorted[sortedN/2]*3 + sorted[int(salt)%sortedN]*7 + sorted[sortedN-1]*11
}

func drain(xs []int32, salt int32) int32 {
	queue := slices.Clone(xs[salt : salt+queueN])
	var acc int32
	for i := range int32(queueN) {
		item := queue[0]
		queue = slices.Delete(queue, 0, 1)
		acc = (acc + item*(i%7+1)) % 1000003
	}
	return acc
}

func main() {
	shorts := make([][]int32, shortCount)
	for g := range shorts {
		shorts[g] = make([]int32, 8+draw(9))
		for i := range shorts[g] {
			shorts[g][i] = draw(1000)
		}
	}
	numbers := make([]int32, numberCount)
	for i := range numbers {
		numbers[i] = draw(10000)
	}
	words := make([]string, wordCount)
	for i := range words {
		words[i] = word()
	}
	particles := make([]Particle, particleN)
	for i := range particles {
		x := draw(10000)
		y := draw(10000)
		weight := draw(100) + 1
		alive := draw(8) != 0
		particles[i] = Particle{int32(i), x, y, weight, 0, alive}
	}
	particlesByY := slices.Clone(particles)
	slices.SortStableFunc(particlesByY, func(a, b Particle) int {
		return cmp.Compare(a.y*100000+a.id, b.y*100000+b.id)
	})
	shortParticles := make([][]Particle, shortRecordN)
	for g := range shortParticles {
		shortParticles[g] = slices.Clone(particlesByY[g*37 : g*37+8+g%9])
	}
	products := make([]Product, productN)
	for i := range products {
		name := word()
		category := "c" + strconv.Itoa(int(draw(32)))
		price := draw(10000)
		stock := draw(100)
		products[i] = Product{int32(i), name, category, price, stock}
	}
	productsByPrice := slices.Clone(products)
	slices.SortStableFunc(productsByPrice, func(a, b Product) int {
		return cmp.Compare(a.price*100000+a.id, b.price*100000+b.id)
	})
	shortWords := make([][]string, shortCount)
	for g := range shortWords {
		shortWords[g] = slices.Clone(words[g : g+8+g%9])
	}

	var check int64
	folds := []func([]int32, int32) int32{
		shortChain, shortSearch, shortIndexed, shortRotate, shortLookup, shortStats, shortZip,
	}
	for range reps {
		salt := draw(1000)

		for _, f := range folds {
			for _, xs := range shorts {
				check = mix(check, f(xs, salt))
			}
		}
		var heads []int32
		for _, xs := range shorts {
			heads = append(heads, xs[:3]...)
		}
		for i := range heads {
			heads[i] += salt
		}
		check = mix(check, sum(heads))

		fresh := refresh(numbers, salt)
		check = mix(check, chain(fresh, salt))
		check = mix(check, filterIndexed(fresh, salt))
		check = mix(check, forIndexed(fresh, salt))
		check = mix(check, search(fresh, salt))
		check = mix(check, stats(fresh))
		check = mix(check, sortNumbers(fresh, salt))
		check = mix(check, distinctNumbers(fresh, salt))
		check = mix(check, zipNumbers(fresh, numbers))
		check = mix(check, windows(fresh, salt))
		check = mix(check, rearrange(fresh, numbers, salt))
		check = mix(check, lookup(fresh, salt))

		check = mix(check, joinWords(words, salt))
		check = mix(check, sortWords(words, salt))
		check = mix(check, searchWords(words, salt))
		check = mix(check, expandWords(words, salt))
	}

	for range rounds {
		salt := draw(1000)

		built := buildParticles(particles, salt)
		check = mix(check, sumX(built, salt))
		check = mix(check, sumX(particles, salt))
		check = mix(check, sumX(particlesByY, salt))
		check = mix(check, weighted(particles, salt))
		check = mix(check, weighted(particlesByY, salt))
		check = mix(check, extremes(particles, salt))
		check = mix(check, selected(particles, salt))
		check = mix(check, selected(particlesByY, salt))
		check = mix(check, searchParticles(particles, salt))
		check = mix(check, sortParticles(particles, salt))
		check = mix(check, moved(particles, salt))
		check = mix(check, split(particlesByY, salt))
		check = mix(check, shortRecords(shortParticles, salt))
		update(particles, salt)
		check = mix(check, sumScore(particles))

		check = mix(check, stockValue(products, salt))
		check = mix(check, stockValue(productsByPrice, salt))
		check = mix(check, searchProducts(productsByPrice, salt))
		check = mix(check, byCategory(products, salt))
		check = mix(check, labels(productsByPrice, salt))
	}

	for range editReps {
		salt := draw(1000)

		for _, xs := range shorts {
			check = mix(check, brackets(xs, salt))
		}
		check = mix(check, undo(numbers, salt))
		for _, xs := range shorts {
			check = mix(check, editNumbers(xs, salt))
		}
		for _, ws := range shortWords {
			check = mix(check, editWords(ws, salt))
		}
		for _, rows := range shortParticles {
			check = mix(check, editParticles(rows, salt))
		}
		check = mix(check, sortedInsert(numbers, salt))
		check = mix(check, drain(numbers, salt))
	}

	fmt.Printf("RESULT=%d\n", check)
}
