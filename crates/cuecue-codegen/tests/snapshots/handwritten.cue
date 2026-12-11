package api

import "strings"

// A server.
#Server: {
	// Host name.
	host: string & strings.MinRunes(1)
	port: int & >=1 & <=65535 | *8080
	tls?: bool
	weight: *1.5 | float
	mode: *"fast" | "safe"
	"max-conns": uint16
	tags: [...string]
	labels: [string]: string
	pair: [int8, string]
	nested: {
		a: int
		b?: null | #Server
	}
	ratio: number
	blob: bytes
	any: _
	secret: string @rust(-)
	when: string @rust(at, type=std::time::SystemTime)
	type: "server"
	...
}

#Color: "red" | *"green" | "blue"

#Shape: "Empty" | {Circle: {radius: float64}} | {Rect: [float64, float64]}

#Either: #Server | #Color | null

#Base: {
	id: uint64
	...
}

#Derived: {
	#Base
	name: string
}

#Count: int & >=0 & <=1000

#Mixed: 1 | "a"

#Big: int & >=-1 & <=4294967296

#Outer: {
	#Inner: {
		v: string
	}
	inner: #Inner
	extra: {k: int, [!~"^k$"]: string}
}

#Twice: {a: int}
#Twice: {b?: string}
