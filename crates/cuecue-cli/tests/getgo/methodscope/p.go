package p

import "mod.test/app/methodscope/q"

// Both private methods belong to the combined interface, in either order.
var MissingForeign = copy([]interface {
	q.Private
	m(int)
}{}, []interface{ m(int) }{})
var MissingLocal = copy([]interface {
	m(int)
	q.Private
}{}, []interface{ q.Private }{})

// Changing the declaration order preserves both methods. Exported names
// identify the same method across packages.
var Reordered = copy([]interface {
	q.Private
	m(int)
}{}, []interface {
	m(int)
	q.Private
}{})
var Exported = copy([]interface {
	q.Public
	M(int)
}{}, []interface{ M(int) }{})
