// Command mathrand writes tests/oracle/math_random.txt: for each float64 function of CUE's math
// package, an FNV-1a digest of its results on 20000 pseudo-random inputs. Build it with the Go
// version of the pinned cue binary (go1.27.4, darwin/arm64) and run: go run . > ../math_random.txt
// With -dump NAME it prints every input and result of NAME instead, to locate a mismatch.
package main

import (
	"flag"
	"fmt"
	"math"
)

const samples = 20000

type rng struct{ s uint64 }

func (r *rng) next() uint64 { // splitmix64
	r.s += 0x9e3779b97f4a7c15
	z := r.s
	z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9
	z = (z ^ (z >> 27)) * 0x94d049bb133111eb
	return z ^ (z >> 31)
}

func (r *rng) float() float64 {
	m := r.next()
	sign := m >> 63
	var e uint64
	switch m % 4 {
	case 0:
		return math.Float64frombits(r.next())
	case 1:
		e = r.next()%61 + 1023 - 30
	default:
		e = r.next()%9 + 1023 - 3
	}
	return math.Float64frombits(sign<<63 | e<<52 | r.next()>>12)
}

func (r *rng) int(n uint64, lo int) int { return int(r.next()%n) + lo }

func seed(name string) uint64 {
	h := uint64(14695981039346656037)
	for i := 0; i < len(name); i++ {
		h = (h ^ uint64(name[i])) * 1099511628211
	}
	return h
}

func canon(x float64) uint64 {
	if x != x {
		return 0x7ff8000000000000
	}
	return math.Float64bits(x)
}

var unary = []struct {
	name string
	f    func(float64) float64
}{
	{"Acos", math.Acos}, {"Acosh", math.Acosh}, {"Asin", math.Asin}, {"Asinh", math.Asinh},
	{"Atan", math.Atan}, {"Atanh", math.Atanh}, {"Cos", math.Cos}, {"Cosh", math.Cosh},
	{"Erf", math.Erf}, {"Erfc", math.Erfc}, {"Erfcinv", math.Erfcinv}, {"Erfinv", math.Erfinv},
	{"Expm1", math.Expm1}, {"Gamma", math.Gamma}, {"J0", math.J0}, {"J1", math.J1},
	{"Log1p", math.Log1p}, {"Logb", math.Logb}, {"Sin", math.Sin}, {"Sinh", math.Sinh},
	{"Sqrt", math.Sqrt}, {"Tan", math.Tan}, {"Tanh", math.Tanh}, {"Y0", math.Y0}, {"Y1", math.Y1},
}

var binary = []struct {
	name string
	f    func(float64, float64) float64
}{
	{"Atan2", math.Atan2}, {"Hypot", math.Hypot}, {"Mod", math.Mod}, {"Remainder", math.Remainder},
}

func main() {
	dump := flag.String("dump", "", "print inputs and results of one function")
	flag.Parse()
	run := func(name string, f func(r *rng) (string, uint64)) {
		if *dump != "" && *dump != name {
			return
		}
		r := &rng{seed(name)}
		h := uint64(14695981039346656037)
		for i := 0; i < samples; i++ {
			in, out := f(r)
			if *dump != "" {
				fmt.Printf("%d %s -> 0x%016x\n", i, in, out)
			}
			for b := 0; b < 64; b += 8 {
				h = (h ^ (out >> b & 0xff)) * 1099511628211
			}
		}
		if *dump == "" {
			fmt.Printf("%s %016x\n", name, h)
		}
	}
	for _, u := range unary {
		run(u.name, func(r *rng) (string, uint64) {
			x := r.float()
			return fmt.Sprint(x), canon(u.f(x))
		})
	}
	for _, b := range binary {
		run(b.name, func(r *rng) (string, uint64) {
			x, y := r.float(), r.float()
			return fmt.Sprint(x, y), canon(b.f(x, y))
		})
	}
	run("Ilogb", func(r *rng) (string, uint64) {
		x := r.float()
		return fmt.Sprint(x), uint64(int64(math.Ilogb(x)))
	})
	run("Jn", func(r *rng) (string, uint64) {
		n, x := r.int(81, -20), r.float()
		return fmt.Sprint(n, x), canon(math.Jn(n, x))
	})
	run("Yn", func(r *rng) (string, uint64) {
		n, x := r.int(81, -20), r.float()
		return fmt.Sprint(n, x), canon(math.Yn(n, x))
	})
	run("Ldexp", func(r *rng) (string, uint64) {
		x, e := r.float(), r.int(2200, -1100)
		return fmt.Sprint(x, e), canon(math.Ldexp(x, e))
	})
}
