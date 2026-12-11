
@experiment(functions)
@pure()
EncodedLen: func(n: int) -> int
DecodedLen: func(x: int) -> int
Decode:     func(s: string) -> bytes
Dump:       func(data: bytes | string) -> string
Encode:     func(src: bytes | string) -> string