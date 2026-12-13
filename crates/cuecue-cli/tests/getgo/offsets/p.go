package offsets

import "unsafe"

var X [1 << 30][1 << 30]uint64

const Alignment = unsafe.Alignof(X)

var _ = unsafe.Add(nil, -(1 << 31))
