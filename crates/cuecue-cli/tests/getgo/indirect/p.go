package indirect

import "unsafe"

type header struct{ ID int }
type packet struct{ *header }

const Offset = unsafe.Offsetof(packet{}.ID)
