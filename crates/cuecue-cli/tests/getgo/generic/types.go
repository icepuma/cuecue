package generic

type Dict[K comparable, V any] map[K]V
type Via[K comparable] Dict[K, []K]
type Good Via[int]
type Bad Via[bool]
type Map Dict[string, int]
type List[T any] []T
type Numbers List[int]
type Functions List[func()]
type Box[T any] struct{ X T }
type Number[T any] struct {
	V T `json:",string"`
}
type Int Number[int]
type Text Number[string]

type Fields struct {
	OK int
	A  Dict[string, int]
	B  Map
	C  List[chan int]
	D  Box[Box[func()]]
	E  Box[Box[int]]
	F  Number[int]
	G  Number[string]
}
