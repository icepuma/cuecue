package layout

import mem "unsafe"

type header struct {
	Kind byte
	ID   uint64
}

type packet struct {
	Flag bool
	header
	Pair [2]int
	Name string
	Data []byte
	End  struct{}
}

var p packet
var nested struct {
	Code uint16
	Head header
}

const (
	IntSize      = mem.Sizeof(int(0))
	PointerSize  = mem.Sizeof(uintptr(0))
	PacketSize   = mem.Sizeof(p)
	PacketAlign  = mem.Alignof(packet{})
	HeaderOffset = mem.Offsetof(p.header)
	IDOffset     = mem.Offsetof(p.ID)
	NestedOffset = mem.Offsetof(nested.Head.ID)
	IDAlign      = mem.Alignof(p.ID)
	PairSize     = mem.Sizeof(p.Pair)
	NameOffset   = mem.Offsetof(packet{}.Name)
	EndOffset    = mem.Offsetof(p.End)
	ArraySize    = mem.Sizeof([3]header{})
	ArrayAlign   = mem.Alignof([3]header{})
	InferredSize = mem.Sizeof([...]int{1, 2, 3})
)

type box[T any] struct {
	A byte
	B T
}

type C[T any] struct {
	Value box[T]
}

type counter uint
type address = uintptr

var packets []packet
var link *packet
var rows *[3]uint16
var count uint16

func read() header { return header{} }

const (
	NestedBox     = mem.Sizeof(box[box[int]]{})
	ForwardSize   = mem.Sizeof(C[C[int]]{})
	ForwardAlign  = mem.Alignof(C[C[int]]{}.Value.B)
	ForwardOffset = mem.Offsetof(C[C[int]]{}.Value.B.Value.B)
	BoxMember     = mem.Offsetof(box[uint16]{}.B)
	Dereferenced  = mem.Sizeof(*link)
	ArrayElement  = mem.Sizeof(rows[0])
	SliceElement  = mem.Alignof(packets[0].ID)
	SliceHeader   = mem.Sizeof(rows[:])
	FuncSize      = mem.Sizeof(read)
	ResultSize    = mem.Sizeof(read())
	ComplexSize   = mem.Sizeof(1 + 2i)
	NarrowComplex = mem.Sizeof(complex(float32(1), float32(2)))
	RealPart      = mem.Sizeof(real(1i))
	Converted     = mem.Sizeof(1.0 + count)
	NestedSize    = mem.Sizeof(mem.Sizeof(0))
	Top           = ^uintptr(0)
	AllBits       = ^uint64(0)
	CounterMax    = ^counter(0)
	AddressMax    = ^address(0)
	ByteMax       = ^byte(0)
	Shifted       = ^(1 << uint8(2))
)

type Matrix [IntSize][2 * 3]uint16
type Record struct {
	Cells [IntSize]uint16
}

const (
	IotaSize  = mem.Sizeof(iota + uint16(1))
	ZeroAlign = mem.Alignof([0]int64{})
	KeyedSize = mem.Sizeof([...]int{4: 1, 2})
)

const text string = "ü"

var another = new([3]byte)

const (
	TextLength    = len(text + string(233))
	RowCapacity   = cap(rows)
	RowLength     = len(another)
	PairLength    = len(p.Pair)
	InnerLength   = len([2][3]int{}[0])
	LiteralLength = len(&[...]int{3: 1})
)

const (
	BuiltinLength = len([...]int{min(1, 2), max(1, 2)})
	ComplexLength = len([...]float64{real(1i), imag(complex(1, 2))})
	NestedLength  = len([...]int{len([...]int{len(rows)})})
)

type reader interface{ Read() uint16 }
type stream[T any] interface {
	reader
	Value() T
}

var input stream[float32]
var failure error

const (
	MethodValue    = mem.Sizeof(input.Read)
	EmbeddedResult = mem.Sizeof(input.Read())
	GenericResult  = mem.Alignof(input.Value())
	MethodExpr     = mem.Alignof(reader.Read(input))
	ErrorText      = mem.Sizeof(failure.Error())
	ShiftedFloat   = mem.Sizeof(1.0<<1 + 'a')
	ShiftedComplex = mem.Sizeof(0i >> 0)
	ShiftedRune    = mem.Alignof('a' << 1)
)
