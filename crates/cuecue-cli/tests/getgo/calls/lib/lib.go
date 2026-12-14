package lib

func Id[T any](arg T) T              { return arg }
func First[Sl ~[]T, T any](arg Sl) T { return arg[0] }
func Value() uint16                  { return 1 }
