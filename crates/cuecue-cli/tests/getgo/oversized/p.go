package oversized

import "unsafe"

var X [1 << 30][1 << 30]uint64

const Size = unsafe.Sizeof(X)

var Y struct {
	A [1 << 30][1 << 30]uint64
	B int
}

const Offset = unsafe.Offsetof(Y.B)
