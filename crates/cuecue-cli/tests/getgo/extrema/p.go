package extrema

type Priority int32
type Word string

const (
	Small     = min(3, -1, 2)
	Large     = max(1<<200, 1<<199)
	Mixed     = max(3, 0.5) / 2
	Nested    = min(7, 8, max(1, 2, 3, 4))
	Negative  = min(2.0/-3, 1.0/-2)
	Text      = min("é", "a")
	Ordered   = max("b", "ä", "a")
	Typed     = min(6, 5, uint32(4))
	Byte      = min(3, byte(4))
	Named     = max(Priority(1), 5)
	AlsoNamed = Named + 1
	Label     = min(Word("foo"), "bar")
	Single    = max(2)
	Bytes     = min(len("ü"), 7)
	Bound     = max(2, 4)
)

type Row [Bound]byte

const (
	Fraction        = min(10, float32(7)) / 3
	Narrow          = float32(0.1) + float32(0.2)
	Wide            = float64(0.1) + 0.2
	Equal           = float32(1.0/3) == 1.0/3
	HalfEven        = float32(1<<24) + 1
	HalfOdd         = float32(1<<24) + 3
	HalfWide        = float64(1<<53) + 3
	Tiny            = float32(0x1p-149)
	Underflow       = float32(0x1p-150)
	AboveHalf       = float32(0x1.00001p-150)
	Largest         = float32(0x1.fffffep127)
	Smallest        = float64(0x1p-1074)
	DoubleUnderflow = float64(0x1p-1075)
	DoubleAboveHalf = float64(0x1.8p-1075)
)

const (
	DeclaredFloat   float32 = 0.1
	DeclaredSingle  float32 = 1.0 / 3
	DeclaredDouble  float64 = 1.0 / 3
	DeclaredMaximum float32 = max(0.1, 0.2)
	DeclaredHex     float32 = 0x1p-150
	DeclaredInteger float32 = 3.0
)
