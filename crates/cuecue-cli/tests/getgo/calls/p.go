package calls

import (
	"unsafe"

	"mod.test/app/calls/lib"
)

func id[T any](x T) T           { return x }
func pair[K, V any](k K, v V) V { return v }
func second[K, V any](v struct {
	K K
	V V
}) V {
	return v.V
}

func elem[T any](v []T) T                          { return v[0] }
func first[A ~[]E, E any](s A) E                   { return s[0] }
func deref[T any](p *T) T                          { return *p }
func lookup[K comparable, V any](m map[K]V, k K) V { return m[k] }
func take[T any](c <-chan T) T                     { return <-c }
func array[T any](a [3]T) T                        { return a[0] }
func apply[T any](f func() T) T                    { return f() }

func variadic[T any](v ...T) T { return v[0] }

func framed[T any](x T) [3]T { return [3]T{x} }
func wrapped[T any](x T) struct {
	Flag byte
	V    T
} {
	return struct {
		Flag byte
		V    T
	}{1, x}
}
func unpack[T any](x box[T]) T { return x.V }

func typed() uint16                             { return 7 }
func tuple() (byte, uint32)                     { return 1, 2 }
func min2[T ~int | ~int32 | ~float64](x, y T) T { return x }

type box[T any] struct{ V T }
type item struct{ X int32 }

func (item) Get() uint16  { return 2 }
func (*item) Ptr() uint32 { return 3 }
func (b box[T]) Value() T { return b.V }

type bytes16 []uint16

var val uint16
var receiver item
var fn = id[uint16]
var untyped = id(2)
var b, n = tuple()
var vi = variadic([]uint16{1}...)

const (
	Plain         = unsafe.Sizeof(typed())
	PlainImported = unsafe.Sizeof(lib.Value())
	LocalExplicit = unsafe.Sizeof(id[uint16](7))
	LocalImplicit = unsafe.Sizeof(id(uint16(7)))
	Variable      = unsafe.Sizeof(id(val))
	Nested        = unsafe.Sizeof(id(id(val)))
	NestedCall    = unsafe.Sizeof(id(typed()))

	ImportedExplicit   = unsafe.Sizeof(lib.Id[uint16](7))
	ImportedImplicit   = unsafe.Sizeof(lib.Id(val))
	ImportedConstraint = unsafe.Sizeof(lib.First([]uint16{}))
	GenericValue       = unsafe.Sizeof(id[uint16])
	InferredFuncVar    = unsafe.Sizeof(fn(7))

	DefaultInt     = unsafe.Sizeof(id(7))
	DefaultBool    = unsafe.Sizeof(id(true))
	DefaultRune    = unsafe.Sizeof(id('A'))
	DefaultString  = unsafe.Sizeof(id("hello"))
	DefaultFloat   = unsafe.Sizeof(id(0.5))
	DefaultComplex = unsafe.Sizeof(id(1i))
	DefaultExpr    = unsafe.Sizeof(id(3 + 2.5))

	InferredVar     = unsafe.Sizeof(untyped)
	InferredTuple   = unsafe.Sizeof(n)
	TupleExpansion  = unsafe.Sizeof(pair(tuple()))
	TwoExplicit     = unsafe.Sizeof(pair[byte, uint32](2, 3))
	TwoImplicit     = unsafe.Sizeof(pair(byte(2), uint32(3)))
	PartialExplicit = unsafe.Sizeof(pair[byte](2, val))

	StructArg = unsafe.Sizeof(second(struct {
		K byte
		V uint16
	}{}))
	SliceArg        = unsafe.Sizeof(elem([]uint16{1}))
	NamedSliceArg   = unsafe.Sizeof(elem(bytes16{1}))
	SliceConstraint = unsafe.Sizeof(first(bytes16{1}))
	SlicePartial    = unsafe.Sizeof(first[bytes16](nil))
	PointerArg      = unsafe.Sizeof(deref(&val))
	MapArg          = unsafe.Sizeof(lookup(map[string]uint16{}, ""))
	ChanArg         = unsafe.Sizeof(take(make(chan uint16)))
	ArrayArg        = unsafe.Sizeof(array([3]uint16{}))
	FuncArg         = unsafe.Sizeof(apply(typed))
	FuncLitArg      = unsafe.Sizeof(apply(func() uint16 { return 0 }))

	Variadic      = unsafe.Sizeof(variadic(val, 7))
	VariadicSlice = unsafe.Sizeof(variadic([]uint16{}...))
	VariadicVar   = unsafe.Sizeof(vi)

	ArrayResult     = unsafe.Sizeof(framed(val))
	StructResult    = unsafe.Sizeof(wrapped(val))
	NamedGenericArg = unsafe.Sizeof(unpack(box[uint16]{}))

	Method        = unsafe.Sizeof(receiver.Get())
	MethodPointer = unsafe.Sizeof(receiver.Ptr())
	MethodGeneric = unsafe.Sizeof(box[uint16]{}.Value())

	Builtin     = unsafe.Sizeof(min(val, 1))
	CommonType  = unsafe.Sizeof(min2(1, 2.5))
	CommonRune  = unsafe.Sizeof(min2(1, 'x'))
	CommonTyped = unsafe.Sizeof(min2(1, int32(2)))

	Binary    = unsafe.Sizeof(id(val + 1))
	Reference = unsafe.Sizeof(id(&val))
	Literal   = unsafe.Sizeof(id(item{}))
	TypedNil  = unsafe.Sizeof(id[*byte](nil))
	AnonFunc  = unsafe.Sizeof(func() uint16 { return 4 }())
	Converted = unsafe.Sizeof(uint32(id(val)))
	Indexed   = unsafe.Sizeof(framed(val)[0])
	Field     = unsafe.Sizeof(wrapped(val).V)
)

type named uint32

func (named) Code() byte { return 1 }

type wrapper struct{ item }
type inner struct{ wrapper }
type holder[T any] struct{ V T }

func (x holder[Other]) GetValue() Other { return x.V }

type callback func() uint16

var asFunc = callback(typed)

func selectKey[K comparable, V any](a map[K]V) K { panic(1) }
func exact[T uint16]() T                         { return 1 }
func infer[S interface{ ~[]T }, T any](s S) T    { return s[0] }

type sequence[Element any] interface{ ~[]Element }

func seq[S sequence[T], T any](s S) T { return s[0] }
func sized[T any](t T) [4]T           { return [4]T{} }
func both[T any](a T) (x, y T)        { return a, a }

var _, b2 = both(uint16(1))
var a any
var arr = [1]func() uint16{typed}
var m = map[int]func() uint16{1: typed}

const (
	MethodExpr          = unsafe.Sizeof(item.Get(receiver))
	NamedMethod         = unsafe.Sizeof(named(0).Code())
	Promoted            = unsafe.Sizeof(inner{}.Get())
	RenamedT            = unsafe.Sizeof(holder[byte]{}.GetValue())
	MapKey              = unsafe.Sizeof(selectKey(map[byte]bool{}))
	ConvertedFunc       = unsafe.Sizeof(callback(nil))
	ConvertedCall       = unsafe.Sizeof(asFunc())
	ExplicitConstraint  = unsafe.Sizeof(exact())
	InterfaceConstraint = unsafe.Sizeof(infer([]uint16{}))
	GenericConstraint   = unsafe.Sizeof(seq([]uint16{}))
	Tuple               = unsafe.Sizeof(b2)
	Deep                = unsafe.Sizeof(id(id(id(id(id(id(id(id(id(id(id(id(id(id(id(id(val)))))))))))))))))
	TypedCall           = unsafe.Sizeof(min2(1, id(2)))
	Assert              = unsafe.Sizeof(a.(uint16))
	ArrayFn             = unsafe.Sizeof(arr[0]())
	MapFn               = unsafe.Sizeof(m[1]())
	ArrayConst          = unsafe.Sizeof(sized(uint16(1)))
	Append              = unsafe.Sizeof(append([]uint16{}, 1))
	Copy                = unsafe.Sizeof(copy([]int{}, []int{}))
)

type Combined interface{ ~[]int | ~string }
type Integer interface{ ~int | ~uint32 }
type Maps interface{ ~map[string]int }
type Fixed interface{ ~[2]byte }
type NestedSlices interface{ ~[2][]byte }
type WithSlice interface{ ~struct{ F []int } }
type WithNumber interface{ ~struct{ F int } }
type All interface {
	comparable
	~int | ~string
}
type Mixed[T ~int | ~[]byte] struct{ V T }
type Comparable[T ~int | ~string] struct{ V T }
type PlainArray[T any] interface{ ~[2]T }
type ComparableArray[T comparable] interface{ ~[2]T }

func floats() (float32, float32) { return 1, 2 }
func small() (uint16, uint16)    { return 1, 2 }
func more() ([]uint16, uint16)   { return nil, 1 }

const (
	ComplexTuple = unsafe.Sizeof(complex(floats()))
	RealTuple    = unsafe.Sizeof(real(complex(floats())))
	ImagTuple    = unsafe.Sizeof(imag(complex(floats())))
	MaxTuple     = unsafe.Sizeof(max(small()))
	MinTuple     = unsafe.Sizeof(min(small()))
	AppendTuple  = unsafe.Sizeof(append(more())[0])
	Recovered    = unsafe.Sizeof(recover())
	MixedReal    = unsafe.Sizeof(real(1i) + float32(1))
	MixedComplex = unsafe.Sizeof(complex(1, 2) + complex64(0))
)
