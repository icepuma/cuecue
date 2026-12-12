package app

type Base struct {
	A       int
	Ignored chan int
}
type Box struct {
	Base
	Extra string
	Mixed *int
}
type Node struct{ Children []*Node }

const A = "a"
const B = A + "b"
const C = 2 * 3
const D = !false
const E = (1 << 7) - 1
const F = 'x'
const G = 2.5 / 2
