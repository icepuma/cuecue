package lengths

import "unsafe"

var _ = unsafe.Slice(new(int), 1<<32)
var _ = unsafe.String(nil, 1<<32)
var _ = unsafe.Add(nil, -(1<<31)-1)
var _ = unsafe.Slice(new(int), uint32(1<<31))
var _ = unsafe.Add(nil, uint32(1<<31))
