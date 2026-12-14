package shadow

import "unsafe"

type min bool
type max uint16
type len string
type cap byte

const (
	Enabled = min(true)
	Limit   = max(512)
	Text    = len("abc")
	Key     = cap(42)
	Width   = unsafe.Sizeof(max(1))
	Size    = unsafe.Sizeof(len("abc"))
	Result  = unsafe.Sizeof(append(1))
)

func append(int) uint16 { return 0 }
