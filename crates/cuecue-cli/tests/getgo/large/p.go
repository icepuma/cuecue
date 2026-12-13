package large

import "unsafe"

const Size = unsafe.Sizeof([1 << 31]byte{})
